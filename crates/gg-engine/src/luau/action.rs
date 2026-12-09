//! `gg.action` (docs/LUAU.md): what players do with the game's actions, by the names `Debug`
//! writes for them.
//!
//! - A layer shares its actions' changes through [`Actions::event_shared`]. They're the tick's
//!   input (the crate's `player_input` module), which every run of the tick reads alike.
//! - Values last from change to change. Presses and releases are the tick's.
//! - A point's action holds where the pointer points in the world ([`Binding::Pointer`]).
//! - A mod reads no action, because no grant reaches its game's input.

use std::sync::Arc;

use gg_core::math::Vec2;
use mlua::{Lua, Table, Value as Lua_, Vector};
#[cfg(feature = "dev")]
use tracing::warn;

use super::api::text_of;
use super::entities::{self, argument};
use super::{Shared, fail, shared};
use crate::codes;
use crate::player_input::WorldInputInternal;
#[cfg(doc)]
use crate::{Actions, Binding};

/// Adds `gg.action` and its functions to `gg`.
pub(super) fn install(lua: &Lua, gg: &Table) -> mlua::Result<()> {
    let action = lua.create_table()?;
    action.raw_set("held", super::hooks::function(lua, held)?)?;
    action.raw_set("axis", super::hooks::function(lua, axis)?)?;
    action.raw_set("axis2", super::hooks::function(lua, axis2)?)?;
    action.raw_set("point", super::hooks::function(lua, point)?)?;
    action.raw_set("pressed", super::hooks::function(lua, pressed)?)?;
    action.raw_set("released", super::hooks::function(lua, released)?)?;
    action.set_readonly(true);
    gg.raw_set("action", action)
}

/// `gg.action.held(action, player?)`: whether the player's action is away from rest. The player
/// is 0 if left out.
fn held(_: &Lua, (action, player): (Lua_, Lua_)) -> mlua::Result<bool> {
    value(action, player, "held").map(|value| value != Vec2::ZERO)
}

/// `gg.action.axis(action, player?)`: an axis's value from -1 to 1, a button's 1 or 0, or a pair
/// of axes' across.
fn axis(_: &Lua, (action, player): (Lua_, Lua_)) -> mlua::Result<f32> {
    value(action, player, "axis").map(|value| value.x)
}

/// `gg.action.axis2(action, player?)`: a pair of axes' value as a vector, of length at most 1.
fn axis2(_: &Lua, (action, player): (Lua_, Lua_)) -> mlua::Result<Vector> {
    let value = value(action, player, "axis2")?;
    Ok(Vector::new(value.x, value.y, 0.0, 0.0))
}

/// `gg.action.point(action, player?)`: a point's x and y in the world as a vector, z 0, or nil
/// before its action first moved.
fn point(_: &Lua, (action, player): (Lua_, Lua_)) -> mlua::Result<Option<Vector>> {
    shared(|shared| {
        let action = name(shared, "point", &action)?;
        let player = match player {
            Lua_::Nil => 0,
            player => player_of(&player, "`gg.action.point`'s player")?,
        };
        let at = shared.world.borrow().action_point(player, &action);
        Ok(at.map(|at| Vector::new(at.x, at.y, 0.0, 0.0)))
    })
}

/// `gg.action.pressed(action, player?)`: the player who moved the action from rest this tick, or
/// nil.
///
/// If several did, it's the lowest. Given `player`, it's that player if that player did.
fn pressed(_: &Lua, (action, player): (Lua_, Lua_)) -> mlua::Result<Option<u8>> {
    shared(|shared| {
        let action = name(shared, "pressed", &action)?;
        let world = shared.world.borrow();
        match player {
            Lua_::Nil => Ok(world.action_pressed(&action)),
            player => {
                let player = player_of(&player, "`gg.action.pressed`'s player")?;
                Ok(world.action_pressed_by(&action, player).then_some(player))
            }
        }
    })
}

/// `gg.action.released(action, player?)`: the player who brought the action back to rest this
/// tick, or nil.
///
/// If several did, it's the lowest. Given `player`, it's that player if that player did.
fn released(_: &Lua, (action, player): (Lua_, Lua_)) -> mlua::Result<Option<u8>> {
    shared(|shared| {
        let action = name(shared, "released", &action)?;
        let world = shared.world.borrow();
        match player {
            Lua_::Nil => Ok(world.action_released(&action)),
            player => {
                let player = player_of(&player, "`gg.action.released`'s player")?;
                Ok(world.action_released_by(&action, player).then_some(player))
            }
        }
    })
}

/// `player` as a player's number, for argument `what`.
///
/// Fails with `script.bad_argument` for a value that isn't a whole number from 0 to 255.
pub(super) fn player_of(player: &Lua_, what: &str) -> mlua::Result<u8> {
    let read = match *player {
        Lua_::Integer(player) => u8::try_from(player).ok(),
        Lua_::Number(player) if player.fract() == 0.0 && (0.0..256.0).contains(&player) => {
            Some(player as u8)
        }
        _ => None,
    };
    read.ok_or_else(|| argument(what, "a whole number from 0 to 255", player))
}

/// Player `player`'s action `action`, for `gg.action.<call>`.
///
/// Fails like [`name`], and with `script.bad_argument` for a player that isn't a whole number
/// from 0 to 255.
fn value(action: Lua_, player: Lua_, call: &str) -> mlua::Result<Vec2> {
    shared(|shared| {
        let action = name(shared, call, &action)?;
        let player = match player {
            Lua_::Nil => 0,
            player => player_of(&player, &format!("`gg.action.{call}`'s player"))?,
        };
        Ok(shared.world.borrow().action(player, &action))
    })
}

/// The action's name, `action`, that `gg.action.<call>` reads, once it may.
///
/// Fails with:
///
/// - `script.loading`: called as a chunk runs, because a chunk runs again as a lockstep joiner
///   loads it.
/// - `mod.ungranted`: called by a mod.
/// - `script.bad_argument`: a name that isn't a string.
///
/// Also fails as mlua does for a name that isn't UTF-8.
fn name(shared: &Shared, call: &str, action: &Lua_) -> mlua::Result<Arc<str>> {
    entities::ticking(shared, "reads an action")?;
    if let Some(held) = &shared.held {
        let message = format!(
            "mod `{}` read an action by `gg.action.{call}`: a mod reads none, as no grant reaches \
             its game's input",
            held.name
        );
        return Err(fail(codes::MOD_UNGRANTED, message));
    }
    let action = match action {
        Lua_::String(name) => text_of(shared, name)?,
        other => {
            return Err(argument(
                &format!("`gg.action.{call}`'s action"),
                "an action's name",
                other,
            ));
        }
    };
    let mut world = shared.world.borrow_mut();
    shared.read.borrow_mut().action(&mut world, &action);
    Ok(action)
}

/// What a development build's run knows of the actions, to check those scripts read
/// (`World::read_action`): those the layers share, and those read that it hasn't checked.
///
/// It checks only once a layer has shared actions ([`Actions::event_shared`]). So a headless run
/// or a replay, which shares none, warns of none. A check only warns, so it never feeds the world.
#[cfg(feature = "dev")]
#[derive(Debug, Default)]
pub(crate) struct Known {
    /// Each shared action's name, as `Debug` writes it.
    shared: Vec<String>,
    /// The names read before any action was shared.
    unchecked: Vec<Arc<str>>,
    warned: Vec<Arc<str>>,
}

#[cfg(feature = "dev")]
impl Known {
    /// Adds `names`, of actions a layer shares, and checks the names read until now.
    pub(crate) fn share(&mut self, names: impl IntoIterator<Item = String>) {
        for name in names {
            if !self.shared.contains(&name) {
                self.shared.push(name);
            }
        }
        let mut unchecked = std::mem::take(&mut self.unchecked);
        self.read(&mut unchecked);
    }

    /// Checks `read`, names scripts read, warning `action.unknown` once of each no shared action
    /// has.
    ///
    /// It keeps them unchecked while no action is shared.
    pub(crate) fn read(&mut self, read: &mut Vec<Arc<str>>) {
        if self.shared.is_empty() {
            self.unchecked.append(read);
            return;
        }
        for name in read.drain(..) {
            if self.shared.iter().any(|shared| **shared == *name) || self.warned.contains(&name) {
                continue;
            }
            let actions = crate::reflect::list(&self.shared);
            warn!(
                code = codes::ACTION_UNKNOWN.as_str(),
                action = &*name,
                "A script reads action {name:?}, which no layer shares, so it reads at rest: the \
                 shared actions are {actions}"
            );
            self.warned.push(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{called, code_of};
    use super::super::{Held, Host};
    use super::*;
    use crate::World;
    use crate::grant::Grant;
    use crate::player_input::PlayerInput;

    /// Player `player`'s `action`, at `value`.
    fn act(player: u8, action: &str, value: Vec2) -> PlayerInput {
        PlayerInput::Action {
            player,
            action: action.to_owned(),
            value,
        }
    }

    /// A script reads each player's actions by name, player 0's if it names none, and the tick's
    /// presses and releases.
    #[test]
    fn a_script_reads_what_players_do_with_actions() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let steer = Vec2::new(0.6, -0.8);
        world.take_player_input(&mut vec![
            act(0, "Jump", Vec2::X),
            act(1, "Steer", steer),
            act(0, "Walk", Vec2::new(-0.5, 0.0)),
        ]);
        let read = "local s = gg.action.axis2(\"Steer\", 1)\n\
                    return gg.action.held(\"Jump\"), gg.action.held(\"Jump\", 1),\n\
                    gg.action.axis(\"Walk\"), s.x, s.y, gg.action.axis(\"Steer\", 1.0),\n\
                    gg.action.pressed(\"Jump\"), gg.action.released(\"Jump\"),\n\
                    gg.action.held(\"Fly\")";
        type Read = (bool, bool, f32, f32, f32, f32, Option<u8>, Option<u8>, bool);
        let read: Read = called(&mut host, &mut world, read, ()).expect("read");
        assert_eq!(
            read,
            (true, false, -0.5, 0.6, -0.8, 0.6, Some(0), None, false)
        );
        world.clear_player_input();
        world.take_player_input(&mut vec![act(0, "Jump", Vec2::ZERO)]);
        let read = "return gg.action.held(\"Jump\"), gg.action.pressed(\"Jump\"),\n\
                    gg.action.released(\"Jump\"), gg.action.axis(\"Walk\")";
        let read: (bool, Option<u8>, Option<u8>, f32) =
            called(&mut host, &mut world, read, ()).expect("read");
        assert_eq!(read, (false, None, Some(0), -0.5), "Walk is still held");
    }

    /// A point reads nil until its action first moves, then each player's own point, the origin
    /// included.
    #[test]
    fn a_script_reads_each_players_point() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let read = "return gg.action.point(\"Point\")";
        let read_none: Option<Vector> = called(&mut host, &mut world, read, ()).expect("read");
        assert_eq!(read_none, None);
        world.take_player_input(&mut vec![
            act(0, "Point", Vec2::ZERO),
            act(1, "Point", Vec2::new(3.5, -4.25)),
        ]);
        let read = "local a, b = gg.action.point(\"Point\"), gg.action.point(\"Point\", 1)\n\
                    return a.x, a.y, b.x, b.y, b.z, gg.action.point(\"Point\", 2)";
        type Read = (f32, f32, f32, f32, f32, Option<Vector>);
        let read: Read = called(&mut host, &mut world, read, ()).expect("read");
        assert_eq!(read, (0.0, 0.0, 3.5, -4.25, 0.0, None));
        let bad = called::<()>(&mut host, &mut world, "gg.action.point(\"Point\", -1)", ());
        assert_eq!(code_of(&bad), Some("script.bad_argument"));
    }

    /// Given a player, `pressed` and `released` say whether that player did, so a press of a
    /// higher player in the same tick isn't hidden by a lower one's.
    #[test]
    fn a_script_reads_each_players_presses() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        world.take_player_input(&mut vec![
            act(0, "Swing", Vec2::X),
            act(1, "Swing", Vec2::X),
        ]);
        let read = "return gg.action.pressed(\"Swing\"), gg.action.pressed(\"Swing\", 1),\n\
                    gg.action.pressed(\"Swing\", 2), gg.action.released(\"Swing\", 1)";
        type Read = (Option<u8>, Option<u8>, Option<u8>, Option<u8>);
        let read: Read = called(&mut host, &mut world, read, ()).expect("read");
        assert_eq!(read, (Some(0), Some(1), None, None));
        world.clear_player_input();
        world.take_player_input(&mut vec![act(1, "Swing", Vec2::ZERO)]);
        let read = "return gg.action.released(\"Swing\", 0), gg.action.released(\"Swing\", 1)";
        let read: (Option<u8>, Option<u8>) = called(&mut host, &mut world, read, ()).expect("read");
        assert_eq!(read, (None, Some(1)));
        let bad = called::<()>(
            &mut host,
            &mut world,
            "gg.action.pressed(\"Swing\", 256)",
            (),
        );
        assert_eq!(code_of(&bad), Some("script.bad_argument"));
    }

    /// Each action a VM reads is queued once for the run to check. The run warns once of a name no
    /// shared action has, and keeps the names read before any action is shared until one is.
    #[cfg(feature = "dev")]
    #[test]
    fn actions_scripts_read_that_none_has_warn_once() {
        let logged = crate::testing::logged();
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        let read = "gg.action.held(\"Jump\")\ngg.action.pressed(\"Jupm\")\n\
                    gg.action.axis(\"Jump\")\ngg.action.axis2(\"Jupm\")";
        for _ in 0..2 {
            called::<()>(&mut host, &mut world, read, ()).expect("read");
        }
        let sets = world.resource::<crate::game_ui::Sets>().expect("queued");
        let queued: Vec<&str> = sets.actions_read().iter().map(|name| &**name).collect();
        assert_eq!(queued, ["Jump", "Jupm"], "each once");
        let mut known = Known::default();
        let mut names: Vec<Arc<str>> = vec!["Jump".into(), "Jupm".into()];
        known.read(&mut names);
        assert!(logged.codes.try_iter().next().is_none(), "none shared yet");
        known.share(["Jump".to_owned(), "Walk".to_owned()]);
        let mut again: Vec<Arc<str>> = vec!["Jupm".into(), "Walk".into()];
        known.read(&mut again);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["action.unknown"]);
    }

    /// Arguments of other kinds are refused, and so is a mod's read, at any grant.
    #[test]
    fn reads_of_actions_gg_action_can_t_take_are_refused() {
        let mut host = Host::new(None).expect("Luau starts");
        let mut world = World::default();
        for text in [
            "gg.action.held(1)",
            "gg.action.axis(\"Walk\", -1)",
            "gg.action.axis2(\"Steer\", 256)",
            "gg.action.held(\"Jump\", 0.5)",
            "gg.action.axis(\"Walk\", \"0\")",
            "gg.action.pressed(nil)",
        ] {
            let ran = called::<()>(&mut host, &mut world, text, ());
            assert_eq!(code_of(&ran), Some("script.bad_argument"), "{text}");
        }
        let grant = Grant::parse(["write"]).expect("capabilities");
        let held = Held::new("skin".to_owned(), grant);
        let mut modded = Host::new(Some((held, 1 << 24))).expect("Luau starts");
        for text in ["gg.action.held(\"Jump\")", "gg.action.pressed(\"Jump\")"] {
            let ran = called::<()>(&mut modded, &mut world, text, ());
            assert_eq!(code_of(&ran), Some("mod.ungranted"), "{text}");
        }
    }
}
