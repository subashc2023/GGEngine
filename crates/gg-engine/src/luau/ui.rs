//! `gg.ui` (docs/LUAU.md): what a script sets of the UIs a layer added, by the names it added them
//! as, and what players pressed and changed of them.
//!
//! - A set is queued in the world and applies once the tick has run (`World::set_ui_for`). What a
//!   UI shows is the run's, never the world's, so a script sets it and never reads it.
//! - What players pressed and changed is the tick's input (the crate's `player_input` module),
//!   which every run of the tick reads alike.
//! - A mod neither sets nor reads a UI, because no grant reaches its game's UIs.

use std::sync::Arc;

use gg_core::math::Vec4;
use mlua::{FromLuaMulti, Function, Lua, Table, Value as Lua_};

use super::action::player_of;
use super::api::text_of;
use super::entities::{self, argument};
use super::{Shared, fail, shared, shown};
use crate::codes;
use crate::game_ui::WorldUi;
use crate::player_input::UiChange;
use crate::{UiData, UiKey};
use crate::{World, WorldInput};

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
    ui.raw_set("set", super::hooks::function(lua, set)?)?;
    ui.raw_set("list", super::hooks::function(lua, list)?)?;
    ui.raw_set("focus", super::hooks::function(lua, focus)?)?;
    ui.raw_set("show", super::hooks::function(lua, show)?)?;
    ui.raw_set("pressed", super::hooks::function(lua, pressed)?)?;
    ui.raw_set("pressed_item", super::hooks::function(lua, pressed_item)?)?;
    ui.raw_set("changed", super::hooks::function(lua, changed)?)?;
    ui.raw_set("of", super::hooks::function(lua, of)?)?;
    ui.set_readonly(true);
    gg.raw_set("ui", ui)
}

/// The registry's table of `gg.ui.of`'s tables, by player.
const OF: &str = "gg.ui.of";

/// `gg.ui.of(player)`: `gg.ui`'s setters, whose sets only `player`'s run applies.
///
/// A VM makes each player's table once and keeps it, so a call after the first allocates nothing.
/// Fails with `mod.ungranted` when called by a mod, and with `script.bad_argument` for a player
/// that isn't a whole number from 0 to 255.
fn of(lua: &Lua, player: Lua_) -> mlua::Result<Table> {
    shared(|shared| {
        if let Some(held) = &shared.held {
            let message = format!(
                "mod `{}` sets a UI by `gg.ui.of`: a mod neither sets nor reads one, as no grant \
                 reaches its game's UIs",
                held.name
            );
            return Err(fail(codes::MOD_UNGRANTED, message));
        }
        Ok(())
    })?;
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
    table.raw_set("set", bound(lua, player, "ui.set", set)?)?;
    table.raw_set("list", bound(lua, player, "ui.list", list)?)?;
    table.raw_set("focus", bound(lua, player, "ui.focus", focus)?)?;
    table.raw_set("show", bound(lua, player, "ui.show", show)?)?;
    table.set_readonly(true);
    kept.raw_set(player, &table)?;
    Ok(table)
}

/// Setter `set`, whose sets only `player`'s run applies, paying for its arguments as `path` does.
fn bound<A: FromLuaMulti + 'static>(
    lua: &Lua,
    player: u8,
    path: &str,
    set: fn(&Lua, A) -> mlua::Result<()>,
) -> mlua::Result<Function> {
    let function = super::hooks::function(lua, move |lua, args: A| {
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
    })?;
    super::hooks::charge_call(lua, path, function)
}

/// `gg.ui.set(ui, name, value)`: a name of the data that the UI's file declares. Or
/// `gg.ui.set(ui, values)`: each name of the table `values`, all or none.
fn set(_: &Lua, (ui, name, value): (Lua_, Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        may(shared, "set", SETS)?;
        let ui = named(shared, "set", "UI", &ui)?;
        let mut world = shared.world.borrow_mut();
        let mut sets = world.set_ui_for(shared.ui_player.get(), &ui);
        let mut set = |name: &Lua_, value: &Lua_| -> mlua::Result<()> {
            let name = named(shared, "set", "name", name)?;
            let value = data(value, || format!("`{}`", shown(name.as_bytes())))?;
            sets.data(&name, value.as_data());
            Ok(())
        };
        match (&name, &value) {
            (Lua_::Table(values), Lua_::Nil) => {
                for pair in values.pairs::<Lua_, Lua_>() {
                    let (name, value) = pair?;
                    set(&name, &value)?;
                }
            }
            (Lua_::Table(_), value) => {
                let expected = "left out where a table gives the names";
                return Err(argument("`gg.ui.set`'s value", expected, value));
            }
            (name, value) => set(name, value)?,
        }
        sets.queue();
        Ok(())
    })
}

/// `gg.ui.list(ui, name, items)`: a list of the UI's data, whole, from an array of tables. Each has
/// its `key`, and its fields.
fn list(_: &Lua, (ui, name, items): (Lua_, Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        may(shared, "list", SETS)?;
        let (ui, name) = (
            named(shared, "list", "UI", &ui)?,
            named(shared, "list", "name", &name)?,
        );
        let what = "`gg.ui.list`'s items";
        let Lua_::Table(items) = &items else {
            return Err(argument(what, "an array of tables", &items));
        };
        let len = items.raw_len();
        if len == 0 && !items.is_empty() {
            let message =
                format!("{what} are an array, `{{ {{ key = 1 }} }}`, not a table by name");
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        let mut world = shared.world.borrow_mut();
        let mut sets = world.set_ui_for(shared.ui_player.get(), &ui);
        sets.list(&name);
        for at in 1..=len {
            let item = items.raw_get::<Lua_>(at)?;
            let Lua_::Table(item) = &item else {
                let what = format!("item {at} of `gg.ui.list`");
                return Err(argument(&what, "a table", &item));
            };
            match item.raw_get::<Lua_>("key")? {
                Lua_::String(key) => sets.item(UiKey::Name(&key.to_str()?)),
                key => sets.item(UiKey::Number(whole(at, &key)?)),
            }
            for pair in item.pairs::<Lua_, Lua_>() {
                let (field, value) = pair?;
                let field = named(shared, "list", "field", &field)?;
                if &*field != "key" {
                    let what = || format!("`{}` of item {at}", shown(field.as_bytes()));
                    sets.field(&field, data(&value, what)?.as_data());
                }
            }
        }
        sets.queue();
        Ok(())
    })
}

/// `gg.ui.focus(ui, node)`: moves the focus to a button or widget, or to one in a container.
fn focus(_: &Lua, (ui, node): (Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        may(shared, "focus", SETS)?;
        let (ui, node) = (
            named(shared, "focus", "UI", &ui)?,
            named(shared, "focus", "node", &node)?,
        );
        let mut world = shared.world.borrow_mut();
        let mut sets = world.set_ui_for(shared.ui_player.get(), &ui);
        sets.focus(&node);
        sets.queue();
        Ok(())
    })
}

/// `gg.ui.show(ui, shown)`: shows the whole UI, or hides it.
fn show(_: &Lua, (ui, shown): (Lua_, Lua_)) -> mlua::Result<()> {
    shared(|shared| {
        may(shared, "show", SETS)?;
        let ui = named(shared, "show", "UI", &ui)?;
        let Lua_::Boolean(shown) = shown else {
            return Err(argument("`gg.ui.show`'s `shown`", "a boolean", &shown));
        };
        let mut world = shared.world.borrow_mut();
        let mut sets = world.set_ui_for(shared.ui_player.get(), &ui);
        sets.show(shown);
        sets.queue();
        Ok(())
    })
}

/// A value for a UI's data, which keeps a script's string while it's copied.
enum Given {
    Plain(UiData<'static>),
    Text(mlua::BorrowedStr),
}

impl Given {
    fn as_data(&self) -> UiData<'_> {
        match self {
            Self::Plain(data) => *data,
            Self::Text(text) => UiData::Text(text),
        }
    }
}

/// `value` for a UI's data. `what` is what's being set, for the refusal.
///
/// - A number, a boolean or a string is itself. A string names an image too.
/// - A vector is a color: linear red, green, blue and alpha.
///
/// Fails with `script.bad_argument` for a value of another kind, and as mlua does for a string that
/// isn't UTF-8.
fn data(value: &Lua_, what: impl FnOnce() -> String) -> mlua::Result<Given> {
    Ok(match value {
        Lua_::Integer(number) => Given::Plain(UiData::Number(*number as f64)),
        Lua_::Number(number) => Given::Plain(UiData::Number(*number)),
        Lua_::Boolean(flag) => Given::Plain(UiData::Flag(*flag)),
        Lua_::String(text) => Given::Text(text.to_str()?),
        Lua_::Vector(color) => {
            let color = Vec4::new(color.x(), color.y(), color.z(), color.w());
            Given::Plain(UiData::Color(color))
        }
        Lua_::Nil => {
            let message = format!(
                "{} is nil, which a UI's data can't be: for no text or no image, set \"\"",
                what()
            );
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        Lua_::Table(_) => {
            let message = format!(
                "{} is a number, a boolean, a string or a color, not a table: `gg.ui.list` sets a \
                 list, and an item holds no other",
                what()
            );
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        other => {
            let expected = "a number, a boolean, a string or a color, which is a vector";
            return Err(argument(&what(), expected, other));
        }
    })
}

/// The most that an item's key is as a number. Luau's numbers hold every whole one up to it.
const MOST_WHOLE: u64 = 1 << 53;

/// The number `key`, of item `at` of a list.
///
/// Fails with `script.bad_argument` for one that isn't whole, from 0 to [`MOST_WHOLE`], and for
/// another kind.
fn whole(at: usize, key: &Lua_) -> mlua::Result<u64> {
    let number = match *key {
        Lua_::Integer(number) => number as f64,
        Lua_::Number(number) => number,
        Lua_::Nil => {
            let message = format!(
                "item {at} of `gg.ui.list` has no `key`: a whole number or a string that no other \
                 item of the list has, by which its nodes keep their state"
            );
            return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
        }
        ref other => {
            let what = format!("the `key` of item {at} of `gg.ui.list`");
            return Err(argument(&what, "a whole number or a string", other));
        }
    };
    if number.fract() != 0.0 || !(0.0..=MOST_WHOLE as f64).contains(&number) {
        let message = format!(
            "the `key` of item {at} of `gg.ui.list` is a whole number from 0, not {number}"
        );
        return Err(fail(codes::SCRIPT_BAD_ARGUMENT, message));
    }
    Ok(number as u64)
}

/// For [`may`]: the call sets a UI.
const SETS: bool = false;

/// For [`may`]: the call reads a UI's presses or changes.
const READS: bool = true;

/// `gg.ui.pressed(ui, node)`: the player who pressed the button this tick, or nil.
///
/// If several did, it's the first in the tick's inputs: the host's before the joiner's.
fn pressed(_: &Lua, (ui, node): (Lua_, Lua_)) -> mlua::Result<Option<u8>> {
    shared(|shared| {
        let (ui, node) = read(shared, "pressed", &ui, &node)?;
        Ok(shared.world.borrow().ui_pressed(&ui, &node))
    })
}

/// `gg.ui.pressed_item(ui, node)`: the key of the list's item whose button `node` was pressed this
/// tick, and the player who pressed it; or nil.
///
/// A button's name holds its item's key as text. So a key that reads as a whole number comes as
/// one, whichever the list was given.
fn pressed_item(lua: &Lua, (ui, node): (Lua_, Lua_)) -> mlua::Result<(Lua_, Option<u8>)> {
    shared(|shared| {
        let (ui, node) = read(shared, "pressed_item", &ui, &node)?;
        let world = shared.world.borrow();
        let Some((player, key)) = world.ui_pressed_item(&ui, &node) else {
            return Ok((Lua_::Nil, None));
        };
        let number = key.parse::<u64>().ok();
        let number = number.filter(|number| *number <= MOST_WHOLE && number.to_string() == key);
        let key = match number {
            Some(number) => Lua_::Number(number as f64),
            None => Lua_::String(lua.create_string(key)?),
        };
        Ok((key, Some(player)))
    })
}

/// `gg.ui.changed(ui, node)`: what a widget holds after this tick's changes, and the player who
/// made the last; or nil.
///
/// The value is a slider's number, a toggle's boolean, the choice of a stepper or a drop-down from
/// 0, or a text field's string.
fn changed(lua: &Lua, (ui, node): (Lua_, Lua_)) -> mlua::Result<(Lua_, Option<u8>)> {
    shared(|shared| {
        let (ui, node) = read(shared, "changed", &ui, &node)?;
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

/// The UI's and node's names, `ui` and `node`, that `gg.ui.<call>` reads, once it may. Each pair is
/// queued once for the run to check.
///
/// Fails as [`may`] and [`named`] do.
fn read(shared: &Shared, call: &str, ui: &Lua_, node: &Lua_) -> mlua::Result<(Arc<str>, Arc<str>)> {
    may(shared, call, READS)?;
    let (ui, node) = (
        named(shared, call, "UI", ui)?,
        named(shared, call, "node", node)?,
    );
    let mut world = shared.world.borrow_mut();
    shared.read.borrow_mut().node(&mut world, &ui, &node);
    Ok((ui, node))
}

/// Fails unless the script may call `gg.ui.<call>` now, which `reads` a UI or sets one:
///
/// - `script.loading`: called as a chunk runs, because a chunk runs again as a lockstep joiner
///   loads it.
/// - `mod.ungranted`: called by a mod.
fn may(shared: &Shared, call: &str, reads: bool) -> mlua::Result<()> {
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
        return Err(fail(codes::MOD_UNGRANTED, message));
    }
    Ok(())
}

/// The `what`, such as a UI's name, that `gg.ui.<call>` was given. The VM keeps it ([`text_of`]).
///
/// Fails with `script.bad_argument` for a name that isn't a string, and as mlua does for one that
/// isn't UTF-8.
fn named(shared: &Shared, call: &str, what: &str, name: &Lua_) -> mlua::Result<Arc<str>> {
    match name {
        Lua_::String(name) => text_of(shared, name),
        other => {
            let what = format!("`gg.ui.{call}`'s {what}");
            Err(argument(&what, "a name, a string", other))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{called, called_within, code_of};
    use super::super::{Held, Host};
    use super::*;
    use crate::World;
    use crate::grant::Grant;
    use crate::player_input::WorldInputInternal;

    /// What `text` queues to set.
    fn queued(text: &str) -> Vec<String> {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        called::<()>(&mut host, &mut world, text, ()).expect("set");
        world.ui_sets()
    }

    /// Each call queues its set in the world, in order.
    #[test]
    fn a_script_queues_what_it_sets_of_a_ui() {
        let sets = queued(
            "gg.ui.set(\"hud\", \"gold\", 30)
             gg.ui.set(\"hud\", \"over\", false)
             gg.ui.set(\"hud\", \"title\", `GOLD {30}`)
             gg.ui.set(\"hud\", \"tint\", vector.create(1, 0, 0, 0.5))
             gg.ui.focus(\"hud\", \"start\")
             gg.ui.show(\"menu\", true)",
        );
        let want = [
            "hud: gold = Number(30.0)",
            "hud: over = Flag(false)",
            "hud: title = Text(\"GOLD 30\")",
            "hud: tint = Color(Vec4(1.0, 0.0, 0.0, 0.5))",
            "hud: focus start",
            "menu: show true",
        ];
        assert_eq!(sets, want);
    }

    /// A table sets each of its names.
    #[test]
    fn a_table_sets_many_names_at_once() {
        let mut sets = queued("gg.ui.set(\"hud\", { gold = 3, hp = 7.5, name = \"Ada\" })");
        sets.sort_unstable();
        let want = [
            "hud: gold = Number(3.0)",
            "hud: hp = Number(7.5)",
            "hud: name = Text(\"Ada\")",
        ];
        assert_eq!(sets, want);
        assert!(queued("gg.ui.set(\"hud\", {})").is_empty());
    }

    #[test]
    fn a_list_is_an_array_of_tables_with_keys() {
        let sets = queued(
            "local items = {
                 { key = 7, icon = \"ui/sword.png\", count = 2 },
                 { key = \"cape\", worn = true },
                 { key = 0 },
             }
             gg.ui.list(\"hud\", \"slots\", table.freeze(items))
             gg.ui.list(\"hud\", \"gone\", {})",
        );
        let want = [
            "hud: slots = [7: count = Number(2.0), icon = Text(\"ui/sword.png\"); \
             cape: worn = Flag(true); 0:]",
            "hud: gone = []",
        ];
        assert_eq!(sets, want);
    }

    /// `gg.ui.of(player)`'s setters queue sets for that player's run alone. Each player's table
    /// is made once.
    #[test]
    fn a_script_sets_a_ui_for_one_players_run() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let text = "local mine = gg.ui.of(1)\n\
                    mine.set(\"hud\", \"gold\", 9)\n\
                    mine.set(\"hud\", { health = 0.5 })\n\
                    mine.list(\"hud\", \"slots\", { { key = 1 } })\n\
                    gg.ui.show(\"hud\", false)\n\
                    gg.ui.of(0).focus(\"hud\", \"play\")\n\
                    gg.ui.of(0).show(\"hud\", true)\n\
                    return rawequal(mine, gg.ui.of(1)), rawequal(mine, gg.ui.of(0))";
        let same: (bool, bool) = called(&mut host, &mut world, text, ()).expect("set");
        assert_eq!(same, (true, false));
        let want = [
            "hud of 1: gold = Number(9.0)",
            "hud of 1: health = Number(0.5)",
            "hud of 1: slots = [1:]",
            "hud: show false",
            "hud of 0: focus play",
            "hud of 0: show true",
        ];
        assert_eq!(world.ui_sets(), want);
        let bad = called::<()>(&mut host, &mut world, "gg.ui.of(-1)", ());
        assert_eq!(code_of(&bad), Some("script.bad_argument"));
        // One that fails leaves the next call for every run.
        let after = "pcall(gg.ui.of(1).set, \"hud\", \"gold\", nil)\n\
                     gg.ui.set(\"hud\", \"gold\", 1)";
        called::<()>(&mut host, &mut world, after, ()).expect("set");
        assert_eq!(world.ui_sets()[want.len()..], ["hud: gold = Number(1.0)"]);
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
        let got: Got = called(&mut host, &mut world, script, ()).expect("an answer");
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
        let after: Option<u8> = called(
            &mut host,
            &mut world,
            "return gg.ui.pressed(\"menu\", \"play\")",
            (),
        )
        .expect("an answer");
        assert_eq!(after, None, "the tick is over");
    }

    /// Sets of numbers, flags and colors, and the reads, allocate nothing once the queue has grown
    /// and the names are kept. mlua allocates for each string it reads the text of, and for each
    /// entry of a table.
    #[test]
    fn a_script_s_sets_of_numbers_allocate_nothing() {
        use super::super::host::lent;

        let Host { lua, shared, .. } = &mut Host::new(None).expect("Luau starts");
        let text = "local red = vector.create(1, 0, 0, 1)
                    return function(gold)
                        gg.ui.set(\"hud\", \"gold\", gold)
                        gg.ui.set(\"hud\", \"over\", gold > 5)
                        gg.ui.set(\"hud\", \"tint\", red)
                        gg.ui.focus(\"hud\", \"play\")
                        gg.ui.show(\"hud\", true)
                        return gg.ui.pressed(\"hud\", \"play\"), gg.ui.pressed_item(\"hud\", \"slot\")
                    end";
        let mut cx = crate::Context::seeded(0);
        let budget = super::super::BUDGET;
        let tick = lent(shared, cx.world_mut(), || {
            shared.budget.set(budget);
            lua.load(text).call::<Function>(())
        });
        let tick = tick.expect("a function");
        let mut tick = |gold: u32| {
            let (allocated, ran) = crate::allocations::counted(|| {
                let ran = lent(shared, cx.world_mut(), || {
                    shared.budget.set(budget);
                    tick.call::<()>(gold)
                });
                cx.set_queued_ui();
                ran
            });
            ran.expect("set");
            allocated
        };
        let _warm: u64 = (0..3).map(&mut tick).sum();
        assert_eq!((3..9).map(tick).sum::<u64>(), 0);
    }

    /// A press of a list's item gives its key, as the list was given it, and the player.
    #[test]
    fn a_script_reads_which_item_was_pressed() {
        use crate::player_input::PlayerInput;

        let mut host = Host::new(None).expect("Luau starts");
        let cases = [
            ("card:7", Lua_::Number(7.0)),
            ("card:0", Lua_::Number(0.0)),
            (
                "card:9007199254740992",
                Lua_::Number(9_007_199_254_740_992.0),
            ),
        ];
        let text = "return gg.ui.pressed_item(\"fight\", \"card\")";
        let mut press = |node: &str| {
            let mut world = World::default();
            let (ui, node) = ("fight".to_owned(), node.to_owned());
            let pressed = PlayerInput::Pressed {
                player: 1,
                ui,
                node,
            };
            world.take_player_input(&mut vec![pressed]);
            called::<(Lua_, Option<u8>)>(&mut host, &mut world, text, ()).expect("an answer")
        };
        for (node, key) in cases {
            assert_eq!(press(node), (key, Some(1)), "{node}");
        }
        // Text that only looks like a number is text still.
        for key in ["fire", "007", "+7", "7.5", "18446744073709551615"] {
            let (got, player) = press(&format!("card:{key}"));
            let got = got.as_string().expect("a string").to_str().expect("UTF-8");
            assert_eq!((&*got, player), (key, Some(1)));
        }
        for other in ["card", "cards:7", "play"] {
            assert_eq!(press(other), (Lua_::Nil, None), "{other}");
        }
    }

    /// Arguments of other kinds are refused, and set nothing. A mod's set and read are refused too,
    /// at any grant.
    #[test]
    fn sets_a_ui_can_t_take_are_refused() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        for (text, says) in [
            ("gg.ui.set(1, \"gold\", 3)", "`gg.ui.set`'s UI"),
            ("gg.ui.set(\"hud\", 2, 3)", "`gg.ui.set`'s name"),
            ("gg.ui.set(\"hud\", \"boss\", nil)", "`boss` is nil"),
            ("gg.ui.set(\"hud\", \"run\", print)", "`run`"),
            ("gg.ui.set(\"hud\", \"slots\", {})", "`gg.ui.list`"),
            ("gg.ui.set(\"hud\", { 1, 2 })", "`gg.ui.set`'s name"),
            ("gg.ui.set(\"hud\", { a = 1, b = {}, c = 2 })", "`b`"),
            ("gg.ui.set(\"hud\", { gold = 3 }, 4)", "left out"),
            ("gg.ui.list(\"hud\", \"slots\", nil)", "an array of tables"),
            ("gg.ui.list(\"hud\", \"slots\", { 1 })", "item 1"),
            (
                "gg.ui.list(\"hud\", \"slots\", { a = { key = 1 } })",
                "an array",
            ),
            (
                "gg.ui.list(\"hud\", \"slots\", { { key = 1 }, {} })",
                "item 2 of `gg.ui.list` has no `key`",
            ),
            (
                "gg.ui.list(\"hud\", \"slots\", { { key = 1.5 } })",
                "not 1.5",
            ),
            ("gg.ui.list(\"hud\", \"slots\", { { key = -1 } })", "not -1"),
            ("gg.ui.list(\"hud\", \"slots\", { { key = 0/0 } })", "whole"),
            (
                "gg.ui.list(\"hud\", \"slots\", { { key = true } })",
                "`key` of item 1",
            ),
            (
                "gg.ui.list(\"hud\", \"slots\", { { key = 1, at = {} } })",
                "`at` of item 1",
            ),
            (
                "gg.ui.list(\"hud\", \"slots\", { { key = 1, 5 } })",
                "`gg.ui.list`'s field",
            ),
            ("gg.ui.focus(\"hud\", 2)", "`gg.ui.focus`'s node"),
            ("gg.ui.show(\"hud\")", "a boolean"),
            ("gg.ui.pressed(\"menu\", 1)", "`gg.ui.pressed`'s node"),
            ("gg.ui.pressed_item(\"menu\", {})", "node"),
            ("gg.ui.changed(nil, \"volume\")", "`gg.ui.changed`'s UI"),
        ] {
            let ran = called::<()>(&mut host, &mut world, text, ());
            assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
            let said = ran.expect_err("refused").to_string();
            assert!(said.contains(says), "{text}: {said}");
        }
        assert!(world.ui_sets().is_empty());
        let grant = Grant::parse(["write"]).expect("capabilities");
        let held = Held::new("skin".to_owned(), grant);
        let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
        for text in [
            "gg.ui.set(\"hud\", \"gold\", 3)",
            "gg.ui.list(\"hud\", \"slots\", {})",
            "gg.ui.focus(\"hud\", \"play\")",
            "gg.ui.show(\"hud\", true)",
            "gg.ui.of(0)",
            "gg.ui.of(0).set(\"hud\", \"gold\", 3)",
            "gg.ui.pressed(\"menu\", \"play\")",
            "gg.ui.pressed_item(\"menu\", \"play\")",
            "gg.ui.changed(\"menu\", \"volume\")",
        ] {
            let ran = called::<()>(&mut modded, &mut world, text, ());
            assert_eq!(code_of(&ran), Some("mod.ungranted"), "{text}");
        }
        assert!(world.ui_sets().is_empty());
        let mod_chunk = modded.load(
            &mut world,
            "mod.luau",
            "local _ = gg.ui.of(0)\nreturn gg.declare(\"ModUi\", {})".to_owned(),
        );
        assert!(
            mod_chunk.is_err_and(|error| error.to_string().contains("mod `skin` sets a UI")),
            "mod chunk refused at gg.ui.of"
        );
        let mut game = Host::new(None).expect("Luau starts");
        game.load(
            &mut world,
            "game.luau",
            "local mine = gg.ui.of(1)\n\
             local GameUi = gg.declare(\"GameUi\", {})\n\
             function GameUi.tick(entity, dt) mine.set(\"hud\", \"gold\", 5) end\n\
             return GameUi"
                .to_owned(),
        )
        .expect("a game's chunk may bind gg.ui.of");

        // Large table walks in `gg.ui.set`, `gg.ui.list`, and `gg.ui.of`'s setters pay interrupts
        // proportional to their entries and fail past a 1,000,000-interrupt budget.
        for call in [
            "local t = table.create(16000, \"x\")\ngg.ui.set(\"hud\", t)",
            "local t = table.create(16000, \"x\")\ngg.ui.of(0).set(\"hud\", t)",
            "local t = table.create(4000, { key = 1, a = 1, b = 2, c = 3 })\n\
             gg.ui.list(\"hud\", \"slots\", t)",
            "local t = table.create(4000, { key = 1, a = 1, b = 2, c = 3 })\n\
             gg.ui.of(0).list(\"hud\", \"slots\", t)",
        ] {
            let mut host = Host::new(None).expect("Luau starts");
            let over = called_within::<()>(&mut host, &mut world, call, (), 1_000_000);
            let err = over.expect_err("table walk exceeds budget").to_string();
            assert!(err.contains("ran past its budget"), "{call}: {err}");
        }
    }
}
