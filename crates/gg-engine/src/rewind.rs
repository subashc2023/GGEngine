//! Time rewound: the world's past ticks kept, so holding an action plays the game backwards.

use std::mem;
use std::sync::Arc;

use crate::ecs::Measured;
use crate::net::MAX_WORLD;
use crate::player_input::{Acting, TickInput, WorldInputInternal};
use crate::{Component, Tick, World};

#[cfg(test)]
mod tests;

/// Keeps the world's last `seconds` of ticks, and plays them back while a player holds `action`.
///
/// A layer's tick calls [`step_rewind`] first and stops there when it returns true.
///
/// - **Kept.** Each tick that runs forward keeps a copy of the world as it starts. The oldest go
///   once there are `seconds` of them, or once the copies hold more than 1 GiB together. A copy
///   counts its content as the world's measure counts it (docs/LUAU.md's sandbox), and a constant
///   for the rest of the world it holds, so every peer drops the same copies. A copy past 1 GiB
///   alone is kept alone.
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
/// Memory is a world's copy per tick, `seconds` × 64 copies, and more under rollback or a SyncTest
/// ([`step_rewind`]). The copies count within 1 GiB together. Spare slots, left by a join's
/// forget, a playback or an author's edit, keep their old copies until reused, and count within
/// that 1 GiB with the copies kept: past it, they go. Beside what docs/DEFECTS.md lists, the ring's
/// memory, spare slots and all, stays within about 5 times that, as a slot reused keeps its room.
/// Copies share the world's component types. A mod's room counts the world once, not each copy.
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

/// The most bytes a [`Rewind`]'s copies hold together, as [`copy_bytes`] counts each: as many as
/// a mod's scripts fill the world to, [`MAX_WORLD`]. No script writes it.
pub(crate) const RING_BYTES: u64 = MAX_WORLD as u64;

/// How many times a new copy's bytes a slot's room may take for the copy to go into it
/// ([`World::room_bytes`]). A slot of more room is copied afresh, so a ring of small copies lets go
/// of the room large ones took, and of tables' room their rows left.
const LARGER: u64 = 4;

/// Bytes each copy counts for what its measure leaves out of the world it holds: the world's own
/// fields, its resources' places, and physics' own state beside its bodies'.
///
/// A copy of a context's world allocates about 1.5 KiB in all, as it shares the component types
/// with the world. Once its physics has stepped 2D and 3D bodies, gone since or not, it allocates
/// about 50 KiB.
const COPY_BYTES: u64 = 64 << 10;

/// The ticks a [`Rewind`] of `seconds` keeps copies of at most: one at least, and [`MOST`].
fn kept_most(seconds: f32) -> usize {
    match seconds / Tick::SECONDS {
        ticks if ticks >= 1.0 => (ticks as usize).min(MOST),
        _ => 1,
    }
}

/// The worlds a [`Rewind`] keeps, as a ring.
///
/// A copy of the world shares them, so its ticks keep and play back as the world's do. A copy that
/// never ticks lets go of them ([`release`]). The world keeps its copies without it, so a kept copy
/// holds no ring.
struct Kept {
    /// The copies, the oldest at `start`. Slots past `len` are spare, kept for their memory.
    worlds: Vec<Arc<World>>,
    /// Each slot's copy's bytes, as [`copy_bytes`] counted them.
    sizes: Vec<u64>,
    start: usize,
    len: usize,
    /// The bytes of the `len` copies kept, together. Drops read only it, never spare slots or
    /// memory, so every peer drops alike, though a joiner's ring starts with no spares.
    held: u64,
    /// The bytes of every slot's copy together, spare ones too, as `sizes` holds them. It steers
    /// only which spare slots go ([`keep`]), never which copies are kept.
    slotted: u64,
    /// What the ring's measures keep, so each walks only the rows changed since. A copy of the
    /// ring measures afresh.
    measured: Measured,
    /// The most bytes the copies hold together: [`RING_BYTES`] but in tests.
    most: u64,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            worlds: Vec::new(),
            sizes: Vec::new(),
            start: 0,
            len: 0,
            held: 0,
            slotted: 0,
            measured: Measured::content(),
            most: RING_BYTES,
        }
    }
}

impl Clone for Kept {
    fn clone(&self) -> Self {
        Self {
            worlds: self.worlds.clone(),
            sizes: self.sizes.clone(),
            start: self.start,
            len: self.len,
            held: self.held,
            slotted: self.slotted,
            measured: Measured::content(),
            most: self.most,
        }
    }

    /// Shares `source`'s copies in the memory this list holds, so a copy each tick (rollback's, a
    /// SyncTest's) allocates nothing. Its measures stay its own: they walk afresh a world they
    /// didn't measure.
    fn clone_from(&mut self, source: &Self) {
        self.worlds.clone_from(&source.worlds);
        self.sizes.clone_from(&source.sizes);
        (self.start, self.len, self.held, self.slotted, self.most) = (
            source.start,
            source.len,
            source.held,
            source.slotted,
            source.most,
        );
    }
}

impl Kept {
    /// The slot of the newest copy, if any.
    fn newest_slot(&self) -> Option<usize> {
        Some((self.start + self.len.checked_sub(1)?) % self.worlds.len())
    }

    /// The newest copy, if any.
    fn newest(&self) -> Option<&World> {
        Some(&self.worlds[self.newest_slot()?])
    }

    /// Drops the oldest copy, leaving its slot spare.
    fn drop_oldest(&mut self) {
        self.held -= self.sizes[self.start];
        self.start = (self.start + 1) % self.worlds.len();
        self.len -= 1;
    }

    /// Drops every copy, leaving their slots spare.
    fn drop_all(&mut self) {
        (self.len, self.held) = (0, 0);
    }
}

/// Plays `world` back a tick if a player holds its [`Rewind`]'s action, else keeps a copy of it.
///
/// Returns whether it played back, so the tick stops there: then nothing else runs, not the scripts
/// or any step. Call it first in a layer's tick. A world without a `Rewind` keeps nothing and
/// returns false: the copies kept before its `Rewind` went, go too.
///
/// A tick that keeps a copy measures the world, walking only the rows changed since. Once it has
/// kept `seconds` of ticks, a tick reuses the oldest copy's memory, so it allocates little more
/// than the world's own changes. Under rollback or a SyncTest, the world's copies that run its
/// ticks again share the ring:
///
/// - While one shares the oldest copy, a tick copies the whole world afresh instead.
/// - The copies it replaced stay alive while those copies do: a copy for each tick predicted, up to
///   rollback's 16, and one under a SyncTest.
pub fn step_rewind(world: &mut World) -> bool {
    let found = world.query::<&Rewind>().next();
    let Some((seconds, held)) =
        found.map(|rewind| (rewind.seconds, world.action_held_by_any(&rewind.action)))
    else {
        if world
            .resource::<Kept>()
            .is_some_and(|kept| !kept.worlds.is_empty())
        {
            release(world);
        }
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
        kept.drop_all();
    }
    let rewound = held && kept.len > 0;
    if rewound {
        // What's the present's: what players hold and the tick's input.
        let acting = world.resource_mut::<Acting>().map(mem::take);
        let input = world.resource_mut::<TickInput>().map(mem::take);
        let newest = kept.newest_slot().expect("one kept");
        world.rewind(&kept.worlds[newest]);
        kept.held -= kept.sizes[newest];
        kept.len -= 1;
        put(world, acting);
        put(world, input);
    } else if !held {
        keep(&mut kept, world, kept_most(seconds));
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
/// renewed for its joiner, and a world restored, such as the joiner's. So peers keep and drop
/// alike after. The slots stay spare, for their memory.
pub(crate) fn forget(world: &mut World) {
    if let Some(kept) = world.resource_mut::<Kept>() {
        kept.drop_all();
    }
}

/// Lets go of the ring that `world` shares with the world it was copied from, or that it kept for
/// a `Rewind` that went ([`step_rewind`]).
///
/// It's for copies that never tick, kept to read, send or reuse: lockstep's to compare and its
/// spares, a server's to write states, and a client's of the server's world. Sharing none, they
/// leave the ring to reuse its memory. The list's memory stays, so the next copy into `world`
/// allocates nothing.
pub(crate) fn release(world: &mut World) {
    if let Some(kept) = world.resource_mut::<Kept>() {
        kept.worlds.clear();
        kept.sizes.clear();
        (kept.start, kept.len, kept.held, kept.slotted) = (0, 0, 0, 0);
    }
}

/// What a copy of `world` holds, as a [`Rewind`]'s ring counts it, alike on every peer:
///
/// - The world's measure of its content, without what the engine may make later, and with the
///   slots no entity holds ([`Measured::content`]).
/// - What the world holds beside it ([`luau::beside`](crate::luau::beside)), such as its saves.
/// - [`COPY_BYTES`], and the record of the last refused scene change at its most
///   ([`REFUSED_MOST`](crate::scene_change::REFUSED_MOST)), whether the world holds one or not. The
///   record isn't saved, so a joiner lacks its host's, and its message may hold one machine's
///   paths.
fn copy_bytes(world: &World, measured: &mut Measured) -> u64 {
    let content = world.measure(measured);
    let beside = crate::luau::beside(world);
    let rest = COPY_BYTES + crate::scene_change::REFUSED_MOST;
    content.saturating_add(beside).saturating_add(rest)
}

/// Keeps a copy of `world` as the newest of `kept`, dropping the oldest past `most` ticks or past
/// the bytes the ring holds ([`Kept::most`]).
///
/// - Past `most` ticks, the oldest copy goes, and its slot takes the new copy.
/// - Past the ring's bytes with the new copy, the oldest copies go, and the spare slots with them
///   but one, which takes the new copy. So the ring's memory holds no copy it doesn't keep but
///   that one. A copy past the ring's bytes alone is kept alone.
/// - Past the ring's bytes with the new copy and the spare slots' copies, the spare slots go but
///   the one that takes the new copy. So every slot's copy counts within the ring's bytes, such as
///   those that forgets left in slots a shorter ring never reached. Spare slots never change what's
///   kept, so peers keep alike though their spares differ.
/// - It copies into the memory of the slot it reuses, unless a copy of the world shares the slot,
///   or the slot's room is more than [`LARGER`] times the new copy's bytes: then it copies the
///   world afresh. A slot's room reads capacities, which differ between peers, so it steers only
///   memory, never what's kept.
/// - Where `most` fell, it drops the slots past it, spare ones too, and keeps the newest copies.
fn keep(kept: &mut Kept, world: &World, most: usize) {
    let bytes = copy_bytes(world, &mut kept.measured);
    while kept.len >= most {
        kept.drop_oldest();
    }
    let mut slots = most;
    while kept.len > 0 && kept.held.saturating_add(bytes) > kept.most {
        kept.drop_oldest();
        // A slot for each copy kept, and one for the new copy.
        slots = most.min(kept.len + 1);
    }
    // The spare slots' bytes, but the next one's, which the new copy takes.
    let next = if kept.len < kept.worlds.len() {
        kept.sizes[(kept.start + kept.len) % kept.worlds.len()]
    } else {
        0
    };
    let spare = (kept.slotted.saturating_sub(kept.held)).saturating_sub(next);
    if (kept.held.saturating_add(bytes)).saturating_add(spare) > kept.most {
        slots = slots.min(kept.len + 1);
    }
    if kept.worlds.len() > slots {
        // The copies kept go first, oldest to newest; the spare slots after, which go but one.
        kept.worlds.rotate_left(kept.start);
        kept.sizes.rotate_left(kept.start);
        kept.start = 0;
        kept.worlds.truncate(slots);
        kept.sizes.truncate(slots);
        kept.slotted = (kept.sizes.iter()).fold(0, |slotted, &size| slotted.saturating_add(size));
    }
    if kept.worlds.len() < most && kept.len == kept.worlds.len() {
        // Room to grow: the new copy goes after the newest, which is the last slot while the ring
        // hasn't wrapped.
        if kept.start != 0 {
            kept.worlds.rotate_left(kept.start);
            kept.sizes.rotate_left(kept.start);
            kept.start = 0;
        }
        kept.worlds.push(Arc::new(world.clone()));
        kept.sizes.push(bytes);
        kept.slotted = kept.slotted.saturating_add(bytes);
    } else {
        let slot = (kept.start + kept.len) % kept.worlds.len();
        let fits = |copy: &&mut World| copy.room_bytes() <= bytes.saturating_mul(LARGER);
        match Arc::get_mut(&mut kept.worlds[slot]).filter(fits) {
            Some(copy) => copy.clone_from(world),
            // A copy of the world, rollback's or a SyncTest's, still holds it, or its room is far
            // more than the copy needs.
            None => kept.worlds[slot] = Arc::new(world.clone()),
        }
        let was = mem::replace(&mut kept.sizes[slot], bytes);
        kept.slotted = kept.slotted.saturating_sub(was).saturating_add(bytes);
    }
    kept.len += 1;
    kept.held = kept.held.saturating_add(bytes);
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

/// How many of the copies in `world`'s ring another copy of the world shares.
#[cfg(test)]
pub(crate) fn shared(world: &World) -> usize {
    let kept = world.resource::<Kept>();
    let worlds = kept.map_or(&[][..], |kept| &kept.worlds);
    let shared = worlds.iter().filter(|copy| Arc::strong_count(copy) > 1);
    shared.count()
}

/// Holds `world`'s ring to `most` bytes in place of [`RING_BYTES`], for a test.
#[cfg(test)]
pub(crate) fn limit(world: &mut World, most: u64) {
    if world.resource::<Kept>().is_none() {
        world.insert_resource(Kept::default());
    }
    world.resource_mut::<Kept>().expect("inserted").most = most;
}

/// What a copy of `world` holds, as the ring counts it.
#[cfg(test)]
pub(crate) fn bytes_of(world: &World) -> u64 {
    copy_bytes(world, &mut Measured::content())
}

/// The ticks `world`'s ring keeps, and what their copies hold together as it counted them.
#[cfg(test)]
pub(crate) fn held(world: &World) -> (usize, u64) {
    world
        .resource::<Kept>()
        .map_or((0, 0), |kept| (kept.len, kept.held))
}

/// The copies in `world`'s ring, spare ones included.
#[cfg(test)]
pub(crate) fn copies(world: &World) -> impl Iterator<Item = &World> {
    let kept = world.resource::<Kept>();
    let worlds = kept.map_or(&[][..], |kept| &kept.worlds);
    worlds.iter().map(|copy| &**copy)
}

/// The copies `world`'s ring keeps, oldest first.
#[cfg(test)]
pub(crate) fn kept(world: &World) -> Vec<&World> {
    let Some(kept) = world.resource::<Kept>() else {
        return Vec::new();
    };
    let slots = (0..kept.len).map(|at| (kept.start + at) % kept.worlds.len());
    slots.map(|slot| &*kept.worlds[slot]).collect()
}
