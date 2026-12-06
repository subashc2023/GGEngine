//! Time rewound: the world's past ticks kept, so holding an action plays the game backwards.

use std::mem;
use std::sync::Arc;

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
///   runs forward from there. Nor are authors' edits: an edit drops the copies kept before it, so
///   playing back stops where the edit left the world, and its log still undoes it.
/// - **Alike in copies.** A copy of the world shares what it kept, so a SyncTest's rerun and
///   rollback's play back as the world did.
/// - **What it isn't.** Snapshot files, scene files and hashes hold none of the copies. A restored
///   run starts with none kept, and so do a lockstep host and its joiner as it joins. A server's
///   client keeps none past each correction to the server's world.
///
/// Memory is a world's copy per tick: `seconds` × 64 copies, and more under rollback or a SyncTest
/// ([`step_rewind`]).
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

/// The worlds a [`Rewind`] keeps, as a ring.
///
/// A copy of the world shares them, so its ticks keep and play back as the world's do. A copy that
/// never ticks lets go of them ([`release`]). The world keeps its copies without it, so a kept copy
/// holds no ring.
#[derive(Default)]
struct Kept {
    /// The copies, the oldest at `start`. Slots past `len` are spare, kept for their memory.
    worlds: Vec<Arc<World>>,
    start: usize,
    len: usize,
}

impl Clone for Kept {
    fn clone(&self) -> Self {
        Self {
            worlds: self.worlds.clone(),
            start: self.start,
            len: self.len,
        }
    }

    /// Shares `source`'s copies in the memory this list holds, so a copy each tick (rollback's, a
    /// SyncTest's) allocates nothing.
    fn clone_from(&mut self, source: &Self) {
        self.worlds.clone_from(&source.worlds);
        (self.start, self.len) = (source.start, source.len);
    }
}

impl Kept {
    /// The newest copy, if any.
    fn newest(&self) -> Option<&World> {
        let newest = (self.start + self.len.checked_sub(1)?) % self.worlds.len();
        Some(&self.worlds[newest])
    }
}

/// Plays `world` back a tick if a player holds its [`Rewind`]'s action, else keeps a copy of it.
///
/// Returns whether it played back, so the tick stops there: then nothing else runs, not the scripts
/// or any step. Call it first in a layer's tick. A world without a `Rewind` keeps nothing and
/// returns false.
///
/// Once it has kept `seconds` of ticks, a tick reuses the oldest copy's memory, so it allocates
/// little more than the world's own changes. Under rollback or a SyncTest, the world's copies that
/// run its ticks again share the ring:
///
/// - While one shares the oldest copy, a tick copies the whole world afresh instead.
/// - The copies it replaced stay alive while those copies do: a copy for each tick predicted, up to
///   rollback's 16, and one under a SyncTest.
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
    // A log's step since the newest copy drops them all. The log's entries hold the world as the
    // step left it, which `World::rewind` mustn't take back past.
    if (kept.newest()).is_some_and(|newest| newest.author_steps() != world.author_steps()) {
        kept.len = 0;
    }
    let most = match seconds / Tick::SECONDS {
        ticks if ticks >= 1.0 => (ticks as usize).min(MOST),
        _ => 1,
    };
    let rewound = held && kept.len > 0;
    if rewound {
        // What's the present's: what players hold and the tick's input.
        let acting = world.resource_mut::<Acting>().map(mem::take);
        let input = world.resource_mut::<TickInput>().map(mem::take);
        world.rewind(kept.newest().expect("one kept"));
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

/// Drops the copies `world`'s [`Rewind`] keeps.
///
/// It's for a world that becomes another at a point every peer shares: a lockstep host's world
/// renewed for its joiner, and a world restored, such as the joiner's. So peers keep alike after.
pub(crate) fn forget(world: &mut World) {
    if let Some(kept) = world.resource_mut::<Kept>() {
        kept.len = 0;
    }
}

/// Lets go of the ring that `world` shares with the world it was copied from.
///
/// It's for copies that never tick, kept to read, send or reuse: lockstep's to compare and its
/// spares, a server's to write states, and a client's of the server's world. Sharing none, they
/// leave the ring to reuse its memory. The list's memory stays, so the next copy into `world`
/// allocates nothing.
pub(crate) fn release(world: &mut World) {
    if let Some(kept) = world.resource_mut::<Kept>() {
        kept.worlds.clear();
        (kept.start, kept.len) = (0, 0);
    }
}

/// How many of the copies in `world`'s ring another copy of the world shares.
#[cfg(test)]
pub(crate) fn shared(world: &World) -> usize {
    let kept = world.resource::<Kept>();
    let worlds = kept.map_or(&[][..], |kept| &kept.worlds);
    let shared = worlds.iter().filter(|copy| Arc::strong_count(copy) > 1);
    shared.count()
}

/// Keeps a copy of `world` as the newest of `kept`, dropping the oldest past `most`.
///
/// It copies into the memory of the slot it reuses, unless a copy of the world shares the slot:
/// then it copies the world afresh.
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
        kept.worlds.push(Arc::new(world.clone()));
        kept.len += 1;
        return;
    }
    let slot = (kept.start + kept.len) % kept.worlds.len();
    match Arc::get_mut(&mut kept.worlds[slot]) {
        Some(copy) => copy.clone_from(world),
        // A copy of the world, rollback's or a SyncTest's, still holds it.
        None => kept.worlds[slot] = Arc::new(world.clone()),
    }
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
