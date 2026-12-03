//! Time rewound: the world's past ticks kept, so holding an action plays the game backwards.

use std::mem;

use crate::player_input::{Acting, TickInput};
use crate::{Component, Tick, World};

#[cfg(test)]
mod tests;

/// Keeps the world's last `seconds` of ticks, and plays them back while a player holds `action`.
///
/// A layer's tick calls [`step_rewind`] first and stops there when it returns true.
///
/// - **Kept.** Each tick that runs forward keeps a copy of the world as it starts. The oldest go
///   once there are `seconds` of them.
/// - **Played back.** A tick while any player holds `action` puts the world back as the newest
///   kept tick started, and drops it. Holding it with none kept holds the world still.
/// - **The present stays.** Players' actions and the tick's input aren't taken back, so letting go
///   runs forward from there.
/// - **What it isn't.** The copies are the run's: snapshots, scene files and hashes hold none, so a
///   restored run, or a lockstep joiner, starts with none kept. Editing the world while it plays
///   doesn't drop them, so rewinding past an edit undoes it in play.
///
/// Memory is a world's copy per tick: `seconds` × 64 copies.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct Rewind {
    /// How far back it keeps, in seconds.
    #[reflect(min = 0.0, default = 10.0)]
    pub seconds: f32,
    /// The action that plays the game backwards while held, named as `Debug` writes it.
    #[reflect(default = String::from("Rewind"))]
    pub action: String,
    /// Whether the latest tick played back. [`step_rewind`] sets it.
    pub rewinding: bool,
    /// The seconds kept as the latest tick ended. [`step_rewind`] sets it.
    pub kept: f32,
}

impl Default for Rewind {
    fn default() -> Self {
        Self {
            seconds: 10.0,
            action: String::from("Rewind"),
            rewinding: false,
            kept: 0.0,
        }
    }
}

/// The most ticks a [`Rewind`] keeps, whatever its `seconds`: ten minutes.
const MOST: usize = 64 * 600;

/// The worlds a [`Rewind`] keeps, as a ring: a copy of the world makes none, so copies never hold
/// copies.
#[derive(Default)]
struct Kept {
    /// The copies, the oldest at `start`. Slots past `len` are spare, kept for their memory.
    worlds: Vec<World>,
    start: usize,
    len: usize,
}

impl Clone for Kept {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Plays `world` back a tick if a player holds its [`Rewind`]'s action, else keeps a copy of it.
///
/// Returns whether it played back, so the tick stops there: then nothing else runs, not the scripts
/// or any step. Call it first in a layer's tick. A world without a `Rewind` keeps nothing and
/// returns false.
///
/// Once it has kept `seconds` of ticks, a tick reuses the oldest copy's memory, so it allocates
/// little more than the world's own changes.
pub fn step_rewind(world: &mut World) -> bool {
    let found = world.query::<&Rewind>().next();
    let Some((seconds, held)) =
        found.map(|rewind| (rewind.seconds, world.action_held_by_any(&rewind.action)))
    else {
        return false;
    };
    let _zone = gg_core::zone!();
    if world.resource::<Kept>().is_none() {
        world.insert_resource(Kept::default());
    }
    let mut kept = mem::take(world.resource_mut::<Kept>().expect("inserted"));
    let most = match seconds / Tick::SECONDS {
        ticks if ticks >= 1.0 => (ticks as usize).min(MOST),
        _ => 1,
    };
    let rewound = held && kept.len > 0;
    if rewound {
        let newest = (kept.start + kept.len - 1) % kept.worlds.len();
        // What's the present's: what players hold and the tick's input.
        let acting = world.resource_mut::<Acting>().map(mem::take);
        let input = world.resource_mut::<TickInput>().map(mem::take);
        world.rewind(&kept.worlds[newest]);
        kept.len -= 1;
        put(world, acting);
        put(world, input);
    } else if !held {
        keep(&mut kept, world, most);
    }
    let ticks = kept.len;
    *world.resource_mut::<Kept>().expect("a copy has one") = kept;
    for rewind in world.query_mut::<&mut Rewind>() {
        rewind.rewinding = rewound;
        rewind.kept = ticks as f32 * Tick::SECONDS;
    }
    held
}

/// Keeps a copy of `world` as the newest of `kept`, dropping the oldest past `most`.
fn keep(kept: &mut Kept, world: &World, most: usize) {
    while kept.len > most.saturating_sub(1) && kept.len > 0 {
        kept.start = (kept.start + 1) % kept.worlds.len();
        kept.len -= 1;
    }
    if kept.worlds.len() < most && kept.len == kept.worlds.len() {
        // Room to grow: the new copy goes after the newest, which is the last slot while the ring
        // hasn't wrapped.
        if kept.start != 0 {
            kept.worlds.rotate_left(kept.start);
            kept.start = 0;
        }
        kept.worlds.push(world.clone());
        kept.len += 1;
        return;
    }
    let slot = (kept.start + kept.len) % kept.worlds.len();
    kept.worlds[slot].clone_from(world);
    kept.len += 1;
}

/// Puts `resource` back into `world`, if there was one.
fn put<T: crate::ecs::Resource + Default>(world: &mut World, resource: Option<T>) {
    let Some(resource) = resource else {
        return;
    };
    match world.resource_mut::<T>() {
        Some(slot) => *slot = resource,
        None => drop(world.insert_resource(resource)),
    }
}
