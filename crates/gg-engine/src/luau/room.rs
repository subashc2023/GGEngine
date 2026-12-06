//! The room a mod's scripts have to add to the world (docs/LUAU.md's sandbox).
//!
//! A run of a mod's VM measures the world as it first adds to it ([`World::measure`], with the
//! saves, and the sounds, music and scene the tick asked for). Each call then counts what it
//! copies into the world, before copying it. A call that would take the measure and the run's
//! counts past [`MAX_WORLD`] fails with `script.world_full`, as a call past the budget fails. So
//! the mod's calls add nothing more until a later run measures room in the world.
//!
//! - The counts come from the world and the scripts' values, never from a VM's memory or a
//!   capacity. So every peer refuses at the same call. A server's client measures its own view,
//!   so its predictions may refuse where the server didn't, and the server's states correct them.
//! - A count before the copy reads the values given: a string by its bytes, sand's cells by the
//!   grid their text makes. What a call makes past that count, such as a prefab's instance or the
//!   room a number calls for ([`Component::made_bytes`](crate::Component::made_bytes)), counts once
//!   made: a call it takes past the most is undone and fails.
//! - A call the room refuses leaves its count out. A call counted that then fails for another
//!   reason, such as `gg.add` of a component the entity has, keeps its count for the run. So does
//!   a count of what a call made, though the call is then undone. So the run's later calls fail
//!   before they copy, and failing calls can't copy without end.
//! - These calls count nothing, so they pass in a full world: one that only takes away, a text or
//!   number that makes no more, a save no larger, a floor taken up or laid over another, and a tile
//!   world's tile set where it's changed already. A carve counts the most it could add.
//! - A `Rewind` keeps a copy of the whole world for each tick its `seconds` keep, so the world
//!   counts once more for each copy ([`Room::times`]).
//!   - The run finds the copies as it first measures the world, and counts more as a call writes,
//!     gives or spawns a `Rewind`.
//!   - A call that keeps more copies is undone past the most, as a number's room is. Once it
//!     passes, it lets go of the ring ([`release_ring`]). A call that keeps fewer passes.
//!   - The copies a call drops stay in the ring until [`step_rewind`](crate::step_rewind) next
//!     keeps a copy or lets go of the ring, so every run counts them until then
//!     ([`most_kept`](crate::rewind::most_kept)).
//! - A mod's tween of a `Rewind`'s field is refused (`gg.tween`): its seconds would change as the
//!   world steps, past the count. The engine's other counts read only integers, text and handles,
//!   which tweens don't ease.
//! - A write of a number reads the room only for a type that makes more than its fields hold, or
//!   a `Rewind`. So a mod's writes cost alike however many tables the world has.
//! - A game's own scripts add without count, like Rust code.
//! - What the world frees during a run counts at the next run's measure.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gg_core::Error;

use super::Shared;
use super::saves::Saves;
use crate::audio::Queue;
use crate::ecs::Measured;
use crate::net::MAX_WORLD;
use crate::{Entity, Rewind, World};

/// What the world's measures keep between runs, which a context's mods share
/// ([`Hosts`](super::Hosts)): they measure one world.
pub(super) type Kept = Rc<RefCell<Measured>>;

/// The world's room for a mod's additions in a run of its VM.
pub(super) struct Room {
    /// The world's measure at the run's first addition, with what the run counted since, and how
    /// many times the room counts it ([`times`](Self::times)); `None` before that addition.
    used: Cell<Option<(u64, u64)>>,
    /// The most bytes the world measures with a run's additions: [`MAX_WORLD`] but in tests.
    most: Cell<u64>,
    /// What the world's measures keep between runs.
    pub(super) kept: RefCell<Kept>,
    /// The tables searches for a `Rewind` have walked, for tests of what a mod's calls cost.
    #[cfg(test)]
    searched: Cell<u64>,
}

impl Room {
    pub(super) fn new() -> Self {
        Self {
            used: Cell::new(None),
            most: Cell::new(MAX_WORLD as u64),
            kept: RefCell::default(),
            #[cfg(test)]
            searched: Cell::new(0),
        }
    }

    /// Starts a run of the VM: its first addition measures the world again.
    pub(super) fn start(&self) {
        self.used.set(None);
    }

    /// Measures `world` as a run first adds to it ([`measured`]), and finds how many times the
    /// room counts it.
    fn first(&self, world: &World, kept: &mut Measured) -> (u64, u64) {
        (measured(world, kept), self.times(world))
    }

    /// How many times `world`'s measure counts toward the most: once, and once more for each copy
    /// of the world that a `Rewind` keeps or its ring holds
    /// ([`most_kept`](crate::rewind::most_kept)), each holding all of it.
    ///
    /// It searches every table for a `Rewind`, so a run does it once, as it first measures.
    fn times(&self, world: &World) -> u64 {
        #[cfg(test)]
        self.searched
            .set(self.searched.get() + world.tables().len() as u64);
        crate::rewind::most_kept(world).saturating_add(1)
    }

    /// The tables searches for a `Rewind` have walked.
    #[cfg(test)]
    pub(super) fn searched(&self) -> u64 {
        self.searched.get()
    }

    /// The most bytes the world measures with a run's additions.
    #[cfg(test)]
    pub(super) fn most(&self) -> u64 {
        self.most.get()
    }

    /// Holds the world to `most` bytes in place of [`MAX_WORLD`], for a test.
    #[cfg(test)]
    pub(super) fn limit(&self, most: u64) {
        self.most.set(most);
    }

    /// The rows the world's measures have walked, for a test of what they cost.
    #[cfg(test)]
    pub(super) fn walked(&self) -> u64 {
        self.kept.borrow().borrow().walked()
    }

    /// How many times the world was measured, for a test of what a mod's calls cost.
    #[cfg(test)]
    pub(super) fn measures(&self) -> u64 {
        self.kept.borrow().borrow().measures()
    }
}

/// Counts what a mod's call is about to copy into `world`, before it copies it, and returns the
/// bytes counted. `bytes` says how many, given what the world's measures keep, such as each
/// component type's size.
///
/// A game's scripts add without count, so `bytes` isn't called for them and the count is 0. A call
/// adding nothing passes in any world.
///
/// Fails with `script.world_full` where the world's measure and what the run counted would pass the
/// most. The count is then left out, as the call copies nothing.
pub(super) fn adds(
    shared: &Shared,
    world: &World,
    bytes: impl FnOnce(&World, &mut Measured) -> u64,
) -> mlua::Result<u64> {
    if shared.held.is_none() {
        return Ok(0);
    }
    let room = &shared.room;
    let kept = room.kept.borrow();
    let mut kept = kept.borrow_mut();
    let bytes = bytes(world, &mut kept);
    if bytes == 0 {
        return Ok(0);
    }
    let (used, times) = (room.used.get()).unwrap_or_else(|| room.first(world, &mut kept));
    let after = used.saturating_add(bytes);
    if after.saturating_mul(times) > room.most.get() {
        room.used.set(Some((used, times)));
        return Err(full(bytes, used, times, room.most.get()));
    }
    room.used.set(Some((after, times)));
    Ok(bytes)
}

/// Counts what a mod's call made in `world` past what [`adds`] counted before the copy, such as a
/// prefab's instance, the room a number calls for, or a `Rewind`'s copies of the world ([`keeps`]
/// first). `bytes` says how many, as for `adds`.
///
/// Fails with `script.world_full` where that takes the world's measure past the most. The caller
/// then undoes what the call made. The count stays, so the run's later calls fail before they make
/// anything.
pub(super) fn added(
    shared: &Shared,
    world: &World,
    bytes: impl FnOnce(&World, &mut Measured) -> u64,
) -> mlua::Result<()> {
    if shared.held.is_none() {
        return Ok(());
    }
    let room = &shared.room;
    let kept = room.kept.borrow();
    let mut kept = kept.borrow_mut();
    let ((used, times), more) = match room.used.get() {
        Some(used) => (used, bytes(world, &mut kept)),
        // A first measure counts what was made already.
        None => (room.first(world, &mut kept), 0),
    };
    let after = used.saturating_add(more);
    room.used.set(Some((after, times)));
    match after.saturating_mul(times) > room.most.get() {
        true => Err(full(more, used, times, room.most.get())),
        false => Ok(()),
    }
}

/// Counts the copies of the world that `entity`'s `Rewind` keeps, as a mod's call just wrote or
/// gave it: the run counts the world once more for each, from here ([`added`] checks them).
///
/// Before the run's first addition, it counts nothing: that addition's measure finds them. Copies
/// a call drops stay in the ring until [`step_rewind`](crate::step_rewind) next keeps a copy or
/// lets go of the ring, so this never lowers the count.
pub(super) fn keeps(shared: &Shared, world: &World, entity: Entity) {
    let room = &shared.room;
    if let Some((used, times)) = room.used.get() {
        let copies = crate::rewind::kept_by(world, entity);
        room.used
            .set(Some((used, times.max(copies.saturating_add(1)))));
    }
}

/// [`keeps`] for each entity at or under `root`, which a mod's spawn just made. Returns whether one
/// holds a `Rewind`, so the spawn lets go of the ring once it passes ([`release_ring`]).
pub(super) fn keeps_under(shared: &Shared, world: &World, root: Entity) -> bool {
    let id = world.component::<Rewind>();
    let Some(id) = id.filter(|_| shared.held.is_some()) else {
        return false;
    };
    let (mut left, mut found) = (vec![root], false);
    while let Some(entity) = left.pop() {
        left.extend(world.children(entity).into_iter().flatten());
        if world.has(entity, id) {
            keeps(shared, world, entity);
            found = true;
        }
    }
    found
}

/// Lets go of `world`'s `Rewind` ring once a mod's call that raised the copies a `Rewind` keeps
/// passed [`added`]'s check: it wrote seconds that keep more, or gave or spawned a `Rewind`.
///
/// Each of the ring's copies holds the world of its tick, within the room that fewer copies left.
/// Were they kept, a mod that each tick empties what it added, keeps a tick more and fills the
/// world again would leave the ring past the room, about 10 times it at 38,400 copies. Every peer
/// runs the same call at the same point, so their rings stay alike.
pub(super) fn release_ring(shared: &Shared, world: &mut World) {
    if shared.held.is_some() {
        crate::rewind::release(world);
    }
}

/// Counts `bytes` that a mod's script is about to declare in `world`'s types, as its chunk runs:
/// its fields' names and defaults ([`declaring_bytes`](crate::ecs::declaring_bytes)).
///
/// Fails, with what to refuse the script with, where the world's measure with them would pass the
/// most.
pub(super) fn declares(shared: &Shared, world: &World, bytes: u64) -> Result<(), String> {
    if shared.held.is_none() || bytes == 0 {
        return Ok(());
    }
    let room = &shared.room;
    let used = measured(world, &mut room.kept.borrow().borrow_mut());
    let times = room.times(world);
    match used.saturating_add(bytes).saturating_mul(times) > room.most.get() {
        true => Err(full_text(bytes, used, times, room.most.get())),
        false => Ok(()),
    }
}

/// What `world` measures, its saves included, and the sounds, music and scene its tick asked for.
fn measured(world: &World, kept: &mut Measured) -> u64 {
    let saves = world.resource::<Saves>().map_or(0, Saves::bytes);
    let queued = world.resource::<Queue>().map_or(0, Queue::bytes);
    let scene = world.scene_asked().map_or(0, |scene| scene.len() as u64);
    let measured = world.measure(kept).saturating_add(saves);
    measured.saturating_add(queued).saturating_add(scene)
}

/// The `script.world_full` error of a call adding `bytes` to a world that measures `used` with
/// what the run added, counted `times` over, past `most`.
fn full(bytes: u64, used: u64, times: u64, most: u64) -> mlua::Error {
    let message = full_text(bytes, used, times, most);
    mlua::Error::external(Error::new("script.world_full", message))
}

fn full_text(bytes: u64, used: u64, times: u64, most: u64) -> String {
    let copies = match times {
        1 => String::new(),
        times => format!(
            ", and as much again for each of the {} copies of it a `Rewind` keeps",
            times - 1
        ),
    };
    format!(
        "the mod's calls would add {bytes} bytes to a world that measures {used} bytes with what \
         they added this tick{copies}, past the most a mod's scripts fill it to, {most}: what they \
         add fails until the world has room"
    )
}

/// The bytes of `value`'s text, if it's a string: what a call copies of it.
pub(super) fn text_bytes(value: &mlua::Value) -> u64 {
    match value {
        mlua::Value::String(text) => text.as_bytes().len() as u64,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use mlua::Value as Lua_;

    use super::super::fields::handle;
    use super::super::tests::{called, code_of};
    use super::super::{Held, Host};
    use crate::audio::Queue;
    use crate::dirs::tests::Scratch;
    use crate::ecs::{Kind, Measured};
    use crate::grant::Grant;
    use crate::reflect::{Ident, Value};
    use crate::{
        Asleep, Belt, Bullet2D, BulletEmitter2D, Component, Context, Entity, Job, Name, Rewind,
        Sand, SwarmSpawner2D, Swarmer2D, TerrainGen, TileGen, TileMap, TileWorld, Transform,
        Tweens, World,
    };

    /// What the scripts ride on.
    #[derive(Clone, Component)]
    struct Counter {
        count: u32,
    }

    /// Rides on each counter and sets a string of 1 MiB there each tick, counting its ticks.
    const GROW: &str = "local MEGABYTE = string.rep(\"x\", 1048576)\n\
        local Grow = gg.declare(\"Grow\", { s = \"\", ticks = 0 }, { on = \"Counter\" })\n\
        function Grow.tick(entity, dt)\n\
            entity[Grow.ticks] = entity[Grow.ticks] + 1\n\
            entity[Grow.s] = MEGABYTE\n\
        end\n\
        return Grow\n";

    /// Rides on each counter with a string of 1 MiB by default, counting its ticks.
    const BIG: &str = "local Big = gg.declare(\"Big\", { s = string.rep(\"x\", 1048576), ticks = 0 },\n\
            { on = \"Counter\" })\n\
        function Big.tick(entity, dt)\n\
            entity[Big.ticks] = entity[Big.ticks] + 1\n\
        end\n\
        return Big\n";

    /// A world of `counters` counters, and a host that has loaded `script`: a game's, or with
    /// `grant` a mod's.
    fn loaded(grant: Option<&[&str]>, script: &str, counters: usize) -> (World, Host, Vec<Entity>) {
        let mut world = World::default();
        world.register::<Counter>().expect("described");
        let counters = (0..counters).map(|_| world.spawn(Counter { count: 0 }));
        let counters = counters.collect();
        let held = grant.map(|grant| {
            let grant = Grant::parse(grant).expect("capabilities");
            (Held::new("grower".to_owned(), grant), 1 << 26)
        });
        let mut host = Host::new(held).expect("Luau starts");
        let text = script.to_owned();
        host.load(&mut world, "grower/grow.luau", text)
            .expect("loads");
        (world, host, counters)
    }

    /// A host of a mod granted `grant`, holding the world to `most` bytes.
    fn modded(grant: &[&str], most: u64) -> Host {
        let grant = Grant::parse(grant).expect("capabilities");
        let held = Held::new("adder".to_owned(), grant);
        let host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
        host.shared.room.limit(most);
        host
    }

    /// The length of field `s` of `component` on each of `counters`, 0 without one.
    fn lengths(world: &World, component: &str, counters: &[Entity]) -> Vec<usize> {
        let length = |&counter: &Entity| match world.get_field(counter, component, "s") {
            Ok(Value::String(text)) => text.len(),
            _ => 0,
        };
        counters.iter().map(length).collect()
    }

    /// A mod's rider takes its default only while the world has room for it, counted before the
    /// copy, so a default of 1 MiB can't ride on every entity. The mod warns `script.error` with
    /// the cause `script.world_full`, and its run goes on for the entities it rides on.
    #[test]
    fn a_mod_s_riders_stop_where_the_world_is_full() {
        let logged = crate::testing::logged();
        let (mut world, mut host, counters) = loaded(Some(&["read:Counter"]), BIG, 64);
        host.shared.room.limit(8 << 20);
        host.run(&mut world);
        let held = lengths(&world, "Big", &counters);
        let riding = held.iter().filter(|&&length| length > 0).count();
        assert!(riding > 0 && riding < 64, "{riding} of 64");
        assert!(held.iter().sum::<usize>() <= 8 << 20);
        for (&counter, &length) in counters.iter().zip(&held) {
            let ticks = world.get_field(counter, "Big", "ticks").ok();
            let expected = (length > 0).then_some(Value::F64(1.0));
            assert_eq!(ticks, expected, "the run goes on for those it rides on");
        }
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["script.error"]);
        let rider = counters[0];
        let text = "local rider = ...\n\
                    rider[gg.component(\"Big\").s] = string.rep(\"y\", 2097152)";
        let ran = called::<()>(&mut host, &mut world, text, handle(rider.to_bits()));
        assert_eq!(code_of(&ran), Some("script.world_full"));
    }

    /// A mod's strings set on many entities stop where the world is full. Later runs measure the
    /// world again, and add only where it has room.
    #[test]
    fn a_mod_s_strings_stop_where_the_world_is_full() {
        let logged = crate::testing::logged();
        let (mut world, mut host, counters) = loaded(Some(&["read:Counter"]), GROW, 16);
        host.shared.room.limit(8 << 20);
        host.run(&mut world);
        let held = lengths(&world, "Grow", &counters);
        let full = held.iter().filter(|&&length| length > 0).count();
        assert!(full > 0 && full < 16, "{held:?}");
        assert!(held.iter().sum::<usize>() <= 8 << 20);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["script.error"]);
        host.run(&mut world);
        assert_eq!(lengths(&world, "Grow", &counters), held);
    }

    /// A game's own scripts add to the world without bound, like Rust code, while a mod's are held
    /// to 1 GiB of world.
    #[test]
    fn a_game_s_scripts_add_to_the_world_without_bound() {
        let (mut world, mut host, counters) = loaded(None, GROW, 16);
        host.shared.room.limit(8 << 20);
        host.run(&mut world);
        assert_eq!(lengths(&world, "Grow", &counters), vec![1 << 20; 16]);
        let (_, modded, _) = loaded(Some(&["read:Counter"]), GROW, 0);
        assert_eq!(
            modded.shared.room.most(),
            1 << 30,
            "the most a joiner takes"
        );
    }

    /// The world fills at the same call on copies of a world stepped alike, whatever each host
    /// measured before or holds in its VM, because the measure reads only the world. A host whose
    /// measures kept the world's rows from a run before counts as one that measures afresh.
    #[test]
    fn the_world_fills_at_the_same_call_on_copies_stepped_alike() {
        let (mut world, mut first, counters) = loaded(Some(&["read:Counter"]), GROW, 16);
        let mut copy = world.clone();
        let (mut other, mut second, _) = loaded(Some(&["read:Counter"]), GROW, 3);
        second.run(&mut other);
        second.run(&mut other);
        let garbage = "local t = {}\nfor i = 1, 10000 do t[i] = { i } end";
        called::<()>(&mut second, &mut other, garbage, ()).expect("garbage");
        for host in [&mut first, &mut second] {
            host.shared.room.limit(8 << 20);
        }
        first.run(&mut world);
        second.run(&mut copy);
        let held = lengths(&world, "Grow", &counters);
        let full = held.iter().filter(|&&length| length > 0).count();
        assert!(full > 0 && full < 16, "{held:?}");
        assert_eq!(lengths(&copy, "Grow", &counters), held);
        assert!(world.difference(&copy).is_none());
        // More room, twice: `first` keeps what it measured of `world`, so it walks again only the
        // rows the run before wrote, while `second` measures another world between, so it walks
        // `copy` afresh.
        let mut full = full;
        for room in [(8 << 20) + (5 << 19), (8 << 20) + (5 << 20)] {
            other.measure(&mut second.shared.room.kept.borrow().borrow_mut());
            for host in [&mut first, &mut second] {
                host.shared.room.limit(room);
            }
            first.run(&mut world);
            second.run(&mut copy);
            let held = lengths(&world, "Grow", &counters);
            let fuller = held.iter().filter(|&&length| length > 0).count();
            assert!(fuller > full && fuller < 16, "{held:?}");
            assert_eq!(lengths(&copy, "Grow", &counters), held);
            assert!(world.difference(&copy).is_none());
            full = fuller;
        }
    }

    /// A run's measure walks only the rows changed since the run before, and reads a string's
    /// length, not its bytes. So a mod that fills its rider's column with strings, then writes a
    /// number there each tick and adds a byte, costs each run two rows' walks, not the column's.
    #[test]
    fn a_run_s_measure_walks_only_the_rows_changed_since() {
        const RIDE: &str = "local R = gg.declare(\"R\", { s = \"\", n = 0 }, { on = \"Counter\" })\n\
                            return R\n";
        let (mut world, mut host, counters) = loaded(Some(&["read:Counter"]), RIDE, 256);
        host.run(&mut world);
        let fill = "local R = gg.component(\"R\")\n\
                    local s = string.rep(\"x\", 65536)\n\
                    for _, c in ipairs(...) do c[R.s] = s end";
        let handles = counters.iter().map(|counter| handle(counter.to_bits()));
        let handles = host.lua.create_sequence_from(handles).expect("a table");
        called::<()>(&mut host, &mut world, fill, handles).expect("filled");
        let each = "local c, tick = ...\n\
                    local R = gg.component(\"R\")\n\
                    c[R.n] = tick\n\
                    c[R.s] = c[R.s] .. \"y\"";
        let mut walked = 0;
        for (tick, &counter) in counters.iter().enumerate().take(4) {
            let args = (handle(counter.to_bits()), tick);
            called::<()>(&mut host, &mut world, each, args).expect("added");
            let now = host.shared.room.walked();
            // The first walks again the rows the fill wrote.
            if tick > 0 {
                assert!(now - walked <= 2, "run {tick} walked {} rows", now - walked);
            }
            walked = now;
        }
    }

    /// A sand grid counts the cells its size calls for before a step makes them: as it's spawned,
    /// and as a number grows it, which is set back where the world hasn't the room. So grids of
    /// 4,096 by 4,096 cells, 32 MiB and more each once made, can't fill the world past the most.
    #[test]
    fn sand_grids_count_their_size_before_they_re_made() {
        let mut world = World::default();
        world.register::<Sand>().expect("described");
        let mut host = modded(&["read:Sand", "write:Sand"], 64 << 20);
        let spawns = "local made = 0\n\
                      for _ = 1, 8 do\n\
                          if pcall(gg.spawn, { Sand = { width = 4096, height = 4096 } }) then\n\
                              made += 1\n\
                          end\n\
                      end\n\
                      return made";
        let made: u32 = called(&mut host, &mut world, spawns, ()).expect("ran");
        assert_eq!(made, 1, "one grid of 4096 by 4096 cells fits 64 MiB");
        let grow = "local small = gg.spawn({ Sand = { width = 64, height = 64 } })\n\
                    local Sand = gg.component(\"Sand\")\n\
                    local grown = pcall(function()\n\
                        small[Sand.width] = 4096\n\
                        small[Sand.height] = 4096\n\
                    end)\n\
                    return grown, small[Sand.width], small[Sand.height]";
        let grown: (bool, u32, u32) = called(&mut host, &mut world, grow, ()).expect("ran");
        assert_eq!(
            grown,
            (false, 4096, 64),
            "the height that passes the room is set back"
        );
        crate::sand::fill(&mut world);
        let measured = world.measure(&mut Measured::default());
        assert!(measured <= 64 << 20, "{measured}");
    }

    /// A text that makes more than it holds, as sand's cells read a run's count as that many
    /// cells, counts what it makes before the copy, in any run. So short texts can't fill the
    /// world past the most.
    #[test]
    fn texts_count_what_they_make_before_they_re_copied() {
        let mut world = World::default();
        world.register::<Sand>().expect("described");
        let mut host = modded(&["write:Sand"], 64 << 20);
        let spawn = "local made = {}\n\
                     for i = 1, 8 do made[i] = gg.spawn({ Sand = { cells = \"64x1:0*64\" } }) end\n\
                     return made";
        let made: mlua::Table = called(&mut host, &mut world, spawn, ()).expect("spawned");
        let made: Vec<Lua_> = made
            .sequence_values()
            .collect::<mlua::Result<_>>()
            .expect("made");
        let grow = "local grid = ...\n\
                    grid[gg.component(\"Sand\").cells] = \"4096x4096:0*16777216\"";
        let mut grown = 0;
        // Each in a run of its own, as ticks would.
        for grid in made {
            let ran = called::<()>(&mut host, &mut world, grow, grid);
            match &ran {
                Ok(()) => grown += 1,
                Err(_) => assert_eq!(code_of(&ran), Some("script.world_full")),
            }
        }
        assert_eq!(grown, 1, "one grid of 4096 by 4096 cells fits 64 MiB");
        let spawn = "gg.spawn({ Sand = { cells = \"4096x4096:0*16777216\" } })";
        let ran = called::<()>(&mut host, &mut world, spawn, ());
        assert_eq!(
            code_of(&ran),
            Some("script.world_full"),
            "a spawn's text too"
        );
        let measured = world.measure(&mut Measured::default());
        assert!(measured <= 64 << 20, "{measured}");
    }

    /// A mod's script declares its fields' defaults into the world's types, so they count against
    /// the world's room as it loads, and a script past it is refused with `script.world_full`.
    #[test]
    fn a_mod_s_declared_defaults_count_against_the_room() {
        let mut world = World::default();
        world.register::<Counter>().expect("described");
        // Each default counts twice, in its slot and in its field's description. A default of 1 MiB
        // keeps the mod's three chunks within the one budget they share.
        let mut host = modded(&["read:Counter"], 5 << 19);
        let loads: Vec<Result<(), String>> = (0..3)
            .map(|n| {
                let text =
                    format!("return gg.declare(\"T{n}\", {{ s = string.rep(\"x\", 1048576) }})\n");
                let loaded = host.load(&mut world, &format!("adder/t{n}.luau"), text);
                loaded.map(|_| ()).map_err(|error| error.code().to_owned())
            })
            .collect();
        let full = Err("script.world_full".to_owned());
        assert_eq!(loads, [Ok(()), full.clone(), full]);
        assert!(world.component_named("T1").is_none());
    }

    /// Each call that adds to the world counts what it adds, so each fails in a full world, as
    /// `script.world_full`, and what it made is undone. Calls that add nothing go on.
    #[test]
    fn each_way_a_mod_adds_to_the_world_counts() {
        let dir = Scratch::new("luau-room-ways");
        let mut cx = Context::seeded(1).root(&dir.0);
        let world = cx.world_mut();
        world.register::<Counter>().expect("described");
        let registered = world.register_all::<(Belt, Asleep, Job, TileWorld)>();
        registered.expect("described");
        let pair = "(entities: {\"0000000000000a01\": (Counter: (count: 1)), \"0000000000000a02\": \
                    (Counter: (count: 2), Parent: (\"0000000000000a01\"))})\n";
        fs::create_dir_all(dir.0.join("prefabs")).expect("a directory");
        let file = dir.0.join("prefabs").join("pair.prefab");
        fs::write(&file, pair).expect("written");
        cx.add_prefab("pair", &file).expect("loaded");
        let held = Held::new("adder".to_owned(), Grant::all());
        let mut host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
        let world = cx.world_mut();
        host.load(world, "adder/grow.luau", GROW.to_owned())
            .expect("loads");
        let grown = world.spawn(Counter { count: 0 });
        world.add_default(grown, "Grow").expect("added");
        let bare = world.spawn(());
        let gone = world.spawn(());
        let line = world.spawn(Belt::default());
        world.spawn((Transform::IDENTITY, TileWorld::default()));
        host.shared.room.limit(0);
        let held = |entity: Entity| handle(entity.to_bits());
        let args = || (held(grown), held(bare), held(gone), held(line));
        let start = "local grown, bare, gone, line = ...\nlocal Grow = gg.component(\"Grow\")\n";
        let entities = cx.world_mut().entities(None).expect("listed").count();
        for adds in [
            "gg.spawn({ Counter = {} })",
            "gg.spawn({}, { prefab = \"prefabs/pair.prefab\" })",
            "gg.add(bare, \"Counter\", {})",
            "grown[Grow.s] = \"x\"",
            "gg.send(grown, \"Ping\", { s = \"x\" })",
            "gg.save(\"x\", {})",
            "gg.tween(grown, Grow.ticks, 1, 1)",
            "gg.play(grown, \"Walk\")",
            "gg.play_sound(\"Ping\")",
            "gg.play_music(\"Theme\")",
            "gg.change_scene(\"scenes/next.scene\")",
            "gg.set_tile(vector.create(0, 0, 0), \"#\")",
            "gg.set_floor(vector.create(0, 0, 0), \"#\")",
            "gg.carve(vector.create(0, 0, 0), 2)",
            "gg.post_job(0, 0, 1)",
            "gg.belt_insert(line, 0, 1)",
            "gg.sleep(grown, 4)",
            "line[gg.component(\"Belt\").length] = 1000000",
        ] {
            let text = format!("{start}{adds}");
            let ran = called::<()>(&mut host, cx.world_mut(), &text, args());
            assert_eq!(code_of(&ran), Some("script.world_full"), "{adds}");
        }
        let world = cx.world_mut();
        assert_eq!(world.entities(None).expect("listed").count(), entities);
        let length = world.get_field(line, "Belt", "length").expect("a belt");
        assert_eq!(length, Value::UInt(2048), "a number set back");
        for goes in [
            "grown[Grow.ticks] = 5",
            "grown[Grow.s] = \"\"",
            "gg.belt_take(line, 0, 8)",
            "line[gg.component(\"Belt\").length] = 1024",
            "gg.remove(grown, \"Counter\")",
            "gg.despawn(gone)",
        ] {
            let text = format!("{start}{goes}");
            let ran = called::<()>(&mut host, cx.world_mut(), &text, args());
            assert!(ran.is_ok(), "{goes}: {ran:?}");
        }
    }

    /// A generated map counts the tiles its size calls for before they're filled, 4 bytes a tile:
    /// as it's spawned, and as a number grows it, which is set back where the world hasn't the
    /// room. So of 16 maps of 2,048 by 2,048 tiles, 16 MiB each, a room of 24 MiB holds one, and
    /// maps fill within what they counted.
    #[test]
    fn generated_maps_count_their_tiles_before_they_re_filled() {
        let grant = [
            "read:TileMap",
            "write:TileMap",
            "read:TileGen",
            "write:TileGen",
            "write:TerrainGen",
        ];
        let spawns = |generator: &str, side: u32| {
            format!(
                "local made = 0\n\
                 for _ = 1, 16 do\n\
                     local size = {{ width = {side}, height = {side} }}\n\
                     if pcall(gg.spawn, {{ TileMap = {{}}, {generator} = size }}) then\n\
                         made += 1\n\
                     end\n\
                 end\n\
                 return made"
            )
        };
        let world = || {
            let mut world = World::default();
            let registered = world.register_all::<(TileMap, TileGen, TerrainGen)>();
            registered.expect("described");
            world
        };
        for generator in ["TileGen", "TerrainGen"] {
            let (mut world, mut host) = (world(), modded(&grant, 24 << 20));
            let made: u32 =
                called(&mut host, &mut world, &spawns(generator, 2048), ()).expect("ran");
            assert_eq!(
                made, 1,
                "{generator}: 24 MiB holds one map of 2,048 by 2,048 tiles"
            );
        }
        let (mut world, mut host) = (world(), modded(&grant, 3 << 20));
        let made: u32 = called(&mut host, &mut world, &spawns("TileGen", 512), ()).expect("ran");
        assert_eq!(made, 2, "3 MiB holds two maps of 512 by 512 tiles");
        crate::tile_gen::fill(&mut world);
        let filled = world
            .query::<&TileMap>()
            .filter(|map| map.tiles.len() == 512);
        assert_eq!(filled.count(), 2);
        let measured = world.measure(&mut Measured::default());
        assert!(measured <= 3 << 20, "{measured}");
        let grow = "local small = gg.spawn({ TileMap = {}, TileGen = { width = 16, height = 16 } })\n\
                    local TileGen = gg.component(\"TileGen\")\n\
                    local grown = pcall(function() small[TileGen.width] = 16384 end)\n\
                    return grown, small[TileGen.width]";
        let grown: (bool, u32) = called(&mut host, &mut world, grow, ()).expect("ran");
        assert_eq!(
            grown,
            (false, 16),
            "the width that passes the room is set back"
        );
    }

    /// An emitter counts the bullets it keeps flying before it fires them: as it's spawned, and as
    /// a number grows them, which is set back where the world hasn't the room. Bullets that fly
    /// until they hit count a volley. Those it fires measure no more than it counted.
    #[test]
    fn an_emitter_counts_its_bullets_before_it_fires_them() {
        let mut world = World::default();
        let registered = world.register_all::<(Transform, BulletEmitter2D, Bullet2D)>();
        registered.expect("described");
        let grant = [
            "read:BulletEmitter2D",
            "write:BulletEmitter2D",
            "write:Transform",
        ];
        let mut host = modded(&grant, 4 << 20);
        let spawn = |count: u32, ticks: u32| {
            format!(
                "return gg.spawn({{ Transform = {{}}, \
                 BulletEmitter2D = {{ count = {count}, ticks = {ticks} }} }})"
            )
        };
        for (count, ticks) in [(100_000, 240), (100_000, 0)] {
            let ran = called::<Lua_>(&mut host, &mut world, &spawn(count, ticks), ());
            let what = format!("{count} bullets for {ticks} ticks");
            assert_eq!(code_of(&ran), Some("script.world_full"), "{what}");
        }
        let gun: Lua_ = called(&mut host, &mut world, &spawn(16, 240), ()).expect("a gun");
        let grow = "local gun = ...\n\
                    local Emitter = gg.component(\"BulletEmitter2D\")\n\
                    local grown = pcall(function() gun[Emitter.count] = 100000 end)\n\
                    return grown, gun[Emitter.count]";
        let grown: (bool, u32) = called(&mut host, &mut world, grow, gun).expect("ran");
        assert_eq!(
            grown,
            (false, 16),
            "the count that passes the room is set back"
        );
        let gun = world.query::<(Entity, &BulletEmitter2D)>().next();
        let gun = gun.expect("a gun").0;
        let id = world.component::<BulletEmitter2D>().expect("registered");
        let counted = world.made_bytes(gun, id);
        let before = world.measure(&mut Measured::default());
        for _ in 0..300 {
            crate::step_physics(&mut world);
        }
        assert_eq!(world.query::<&Bullet2D>().count(), 16 * 30);
        let fired = world.measure(&mut Measured::default()) - before;
        assert!(fired <= counted, "{fired} fired of {counted} counted");
    }

    /// A spawner counts its most swarmers before it spawns them, each an instance of its prefab: a
    /// mod's `most` past the world's room is set back, and those spawned measure no more than it
    /// counted. A mod's tween of its rate goes on: the count reads only integers, which tweens
    /// don't ease.
    #[test]
    fn a_spawner_counts_its_most_swarmers_before_it_spawns_them() {
        let mut world = World::default();
        let registered = world.register_all::<(Transform, SwarmSpawner2D, Swarmer2D, Tweens)>();
        registered.expect("described");
        let mut scratch = world.scratch();
        let foe = scratch.spawn((Transform::IDENTITY, Swarmer2D::default()));
        let text = scratch.save_scene(&[foe]).expect("saved");
        let path = "foe.prefab";
        let assets = world.assets_mut();
        let foe = assets.add_prefab(path.into(), path.into(), Some(text.into()));
        let spawner = SwarmSpawner2D {
            prefab: Some(foe),
            rate: 640.0,
            most: 8,
            ..SwarmSpawner2D::default()
        };
        let spawner = world.spawn((Transform::IDENTITY, spawner));
        let grant = [
            "read:SwarmSpawner2D",
            "write:SwarmSpawner2D",
            "write:Tweens",
        ];
        let mut host = modded(&grant, 1 << 20);
        let most = "local spawner, most = ...\n\
                    local Spawner = gg.component(\"SwarmSpawner2D\")\n\
                    local set = pcall(function() spawner[Spawner.most] = most end)\n\
                    return set, spawner[Spawner.most]";
        let at = |most: u32| (handle(spawner.to_bits()), most);
        let set: (bool, u32) = called(&mut host, &mut world, most, at(1_000_000)).expect("ran");
        assert_eq!(set, (false, 8), "a million swarmers pass the room");
        let set: (bool, u32) = called(&mut host, &mut world, most, at(64)).expect("ran");
        assert_eq!(set, (true, 64));
        let id = world.component::<SwarmSpawner2D>().expect("registered");
        let counted = world.made_bytes(spawner, id);
        let before = world.measure(&mut Measured::default());
        for _ in 0..16 {
            crate::step_physics(&mut world);
        }
        assert_eq!(world.query::<&Swarmer2D>().count(), 64);
        let spawned = world.measure(&mut Measured::default()) - before;
        assert!(spawned <= counted, "{spawned} spawned of {counted} counted");
        let ramp = "local spawner = ...\n\
                    gg.tween(spawner, gg.component(\"SwarmSpawner2D\").rate, 1280, 1)";
        let held = handle(spawner.to_bits());
        called::<()>(&mut host, &mut world, ramp, held).expect("a rate ramped");
        assert_eq!(world.query::<&Tweens>().count(), 1);
    }

    /// A `Rewind` keeps a copy of the whole world for each tick its seconds keep, so the world
    /// counts once more for each. A mod's spawn that fits the world fails beside a `Rewind` of a
    /// quarter of a second, and a mod's `Rewind` or seconds that keep past the room are refused
    /// or set back. A mod's tween of them is refused, because it would write them as the world
    /// steps.
    #[test]
    fn a_rewind_counts_the_world_again_for_each_copy_it_keeps() {
        let mut world = World::default();
        world.register_all::<(Name, Rewind)>().expect("described");
        for _ in 0..16 {
            world.spawn(Name("x".repeat(4096)));
        }
        let grant = ["read:Rewind", "write:Rewind", "write:Name", "write:Tweens"];
        let mut host = modded(&grant, 4 << 20);
        let kept = "gg.spawn({ Rewind = { seconds = 600 } })";
        let ran = called::<()>(&mut host, &mut world, kept, ());
        assert_eq!(
            code_of(&ran),
            Some("script.world_full"),
            "ten minutes of copies"
        );
        assert!(world.query::<&Rewind>().next().is_none());
        // A quarter of a second: 16 copies.
        let rewind = Rewind {
            seconds: 0.25,
            ..Rewind::default()
        };
        let rewind = world.spawn(rewind);
        let named = "gg.spawn({ Name = string.rep(\"y\", 262144) })";
        let ran = called::<()>(&mut host, &mut world, named, ());
        assert_eq!(
            code_of(&ran),
            Some("script.world_full"),
            "256 KiB, 17 times"
        );
        let longer = "local rewind = ...\n\
                      local Rewind = gg.component(\"Rewind\")\n\
                      local set = pcall(function() rewind[Rewind.seconds] = 60 end)\n\
                      return set, rewind[Rewind.seconds]";
        let held = handle(rewind.to_bits());
        let set: (bool, f32) = called(&mut host, &mut world, longer, held).expect("ran");
        assert_eq!(
            set,
            (false, 0.25),
            "seconds that keep past the room are set back"
        );
        let tween = "local rewind = ...\n\
                     gg.tween(rewind, gg.component(\"Rewind\").seconds, 60, 1)";
        let ran = called::<()>(&mut host, &mut world, tween, held);
        assert_eq!(
            code_of(&ran),
            Some("script.bad_argument"),
            "a tween of them"
        );
        world.despawn(rewind).expect("alive");
        called::<()>(&mut host, &mut world, named, ()).expect("256 KiB fits once");
    }

    /// A send refused pays the budget for its walk of the event, an interrupt a pair. So a mod's
    /// loop of refused sends fails past its tick's budget soon, where each send walked 200,000
    /// pairs for one interrupt.
    #[test]
    fn refused_sends_pay_for_their_walks() {
        let held = Held::new("sender".to_owned(), Grant::all());
        let mut host = Host::new(Some((held, 1 << 26))).expect("Luau starts");
        host.shared.room.limit(0);
        let mut world = World::default();
        let target = world.spawn(());
        let text = "local target = ...\n\
                    local event = {}\n\
                    for i = 1, 200000 do event[\"k\" .. i] = i end\n\
                    local refused = 0\n\
                    for _ = 1, 20 do\n\
                        if not pcall(gg.send, target, \"Big\", event) then refused += 1 end\n\
                    end\n\
                    return refused";
        let start = Instant::now();
        let ran = called::<u32>(&mut host, &mut world, text, handle(target.to_bits()));
        let message = ran.expect_err("past the budget").to_string();
        assert!(message.contains("ran past their budget"), "{message}");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{:?}",
            start.elapsed()
        );
    }

    /// An emitter counts a volley at each step, each bullet for its `ticks`: a step fires one at
    /// most, and scripts write `every` and `wait`. So a mod that sets `wait` to 0 each tick, firing
    /// at each step, keeps its bullets within the count and the world within its room. A mod's
    /// tween of its aim goes on: the count reads only integers, which tweens don't ease.
    #[test]
    fn an_emitter_s_bullets_stay_counted_though_a_mod_resets_its_wait() {
        let mut world = World::default();
        let registered = world.register_all::<(Transform, BulletEmitter2D, Bullet2D, Tweens)>();
        registered.expect("described");
        let grant = [
            "read:BulletEmitter2D",
            "write:BulletEmitter2D",
            "write:Transform",
            "write:Tweens",
        ];
        let room = 4 << 20;
        let mut host = modded(&grant, room);
        let spawn = "return gg.spawn({ Transform = {}, \
                     BulletEmitter2D = { count = 16, ticks = 240, every = 240 } })";
        let gun: Lua_ = called(&mut host, &mut world, spawn, ()).expect("a gun");
        let entity = world.query::<(Entity, &BulletEmitter2D)>().next();
        let entity = entity.expect("a gun").0;
        let id = world.component::<BulletEmitter2D>().expect("registered");
        let counted = world.made_bytes(entity, id);
        let before = world.measure(&mut Measured::default());
        let reset = "local gun = ...\n\
                     gun[gg.component(\"BulletEmitter2D\").wait] = 0";
        for _ in 0..240 {
            called::<()>(&mut host, &mut world, reset, gun.clone()).expect("reset");
            crate::step_physics(&mut world);
        }
        let bullets = world.query::<&Bullet2D>().count();
        assert_eq!(
            bullets,
            16 * 239,
            "a volley at each step, each for 240 ticks"
        );
        let measured = world.measure(&mut Measured::default());
        let fired = measured - before;
        assert!(fired <= counted, "{fired} fired of {counted} counted");
        assert!(measured <= room, "{measured}");
        let sweep = "local gun = ...\n\
                     gg.tween(gun, gg.component(\"BulletEmitter2D\").angle, 3, 1)";
        called::<()>(&mut host, &mut world, sweep, gun).expect("an aim swept");
        assert_eq!(world.query::<&Tweens>().count(), 1);
    }

    /// A mod's writes of a spawner's numbers count its prefab's instance from the prefab's text
    /// once, not twice a write. So a budget of them costs about what plain writes do.
    #[test]
    fn a_spawner_s_writes_load_its_prefab_once() {
        let mut world = World::default();
        let registered = world.register_all::<(Transform, SwarmSpawner2D, Swarmer2D, Name)>();
        registered.expect("described");
        let mut scratch = world.scratch();
        let foe = scratch.spawn((Transform::IDENTITY, Swarmer2D::default()));
        for n in 0..19 {
            let part = scratch.spawn((Transform::IDENTITY, Name(format!("part {n}"))));
            scratch.set_parent(part, Some(foe)).expect("parented");
        }
        let text = scratch.save_scene(&[foe]).expect("saved");
        let path = "foe.prefab";
        let assets = world.assets_mut();
        let foe = assets.add_prefab(path.into(), path.into(), Some(text.into()));
        let spawner = SwarmSpawner2D {
            prefab: Some(foe),
            most: 8,
            ..SwarmSpawner2D::default()
        };
        let spawner = world.spawn((Transform::IDENTITY, spawner));
        let mut host = modded(&["read:SwarmSpawner2D", "write:SwarmSpawner2D"], 1 << 30);
        let writes = "local spawner = ...\n\
                      local Spawner = gg.component(\"SwarmSpawner2D\")\n\
                      for i = 1, 2000 do spawner[Spawner.rate] = i end";
        let loaded = crate::ecs::instances_loaded();
        let held = handle(spawner.to_bits());
        called::<()>(&mut host, &mut world, writes, held).expect("written");
        let loads = crate::ecs::instances_loaded() - loaded;
        assert_eq!(loads, 1, "2,000 writes load the prefab once");
    }

    /// A mod's tile set counts what it adds to a map's row before it copies: the row's spaces up to
    /// the tile, and the symbol's bytes. A carve counts what its character adds past those of the
    /// tiles it replaces. So neither fills the world past its room.
    #[test]
    fn a_mod_s_tiles_count_what_they_add_to_a_map_s_rows() {
        let mapped = || {
            let mut world = World::default();
            world
                .register_all::<(Transform, TileMap)>()
                .expect("described");
            // A row of 4,096 solid tiles, and 511 empty rows that a set fills out to it.
            let mut tiles = vec!["#".repeat(4096)];
            tiles.extend((1..512).map(|_| String::new()));
            let map = TileMap {
                tiles,
                legend: vec![crate::Tile::new('#', 0).solid()],
                ..TileMap::default()
            };
            world.spawn((Transform::IDENTITY, map));
            world
        };
        let grant = ["read:TileMap", "write:TileMap"];
        let mut world = mapped();
        let before = world.measure(&mut Measured::default());
        let mut host = modded(&grant, before + (64 << 10));
        let set = "local made = 0\n\
                   for row = 1, 511 do\n\
                       if pcall(gg.set_tile, vector.create(4095.5, -row - 0.5, 0), \"#\") then\n\
                           made += 1\n\
                       end\n\
                   end\n\
                   return made";
        let made: u32 = called(&mut host, &mut world, set, ()).expect("ran");
        assert!(
            made > 0 && made <= 16,
            "{made} rows of 4,096 bytes in 64 KiB"
        );
        let measured = world.measure(&mut Measured::default());
        assert!(measured <= before + (64 << 10), "{measured} over {before}");
        let mut world = mapped();
        let before = world.measure(&mut Measured::default());
        let mut host = modded(&grant, before + (8 << 10));
        let carve = "return gg.carve(vector.create(2048, -0.5, 0), 4096, \"\u{1D11E}\")";
        let ran = called::<u32>(&mut host, &mut world, carve, ());
        assert_eq!(
            code_of(&ran),
            Some("script.world_full"),
            "3 bytes more a tile"
        );
        assert_eq!(world.measure(&mut Measured::default()), before);
        let carve = "return gg.carve(vector.create(2048, -0.5, 0), 4096, \"x\")";
        let carved: u32 = called(&mut host, &mut world, carve, ()).expect("carved");
        assert_eq!(carved, 4096, "a character of a byte carves in place");
    }

    /// A mod's writes cost what they cost in a world of one table, however many tables its types
    /// make. A write of a number reads the room only for a type that makes more than its fields
    /// hold, or a `Rewind`. A run measures the world, and searches its tables for a `Rewind`, once,
    /// as it first adds. So 12 types making 4,096 tables can't make each write measure or search
    /// them all.
    #[test]
    fn a_mod_s_writes_cost_alike_however_many_tables_the_world_has() {
        // The tables in a world of a table for each set of `types` types, and the tables a mod's
        // run of `writes` writes of each kind searched.
        let searched = |types: u32, writes: u32| {
            let mut world = World::default();
            let registered = world.register_all::<(Counter, Belt, Rewind)>();
            registered.expect("described");
            let text = vec![(
                Ident::Borrowed("s"),
                Kind::Text,
                Value::String(String::new()),
            )];
            world.declare("Note", "", text).expect("declared");
            for n in 0..types {
                let number = vec![(Ident::Borrowed("n"), Kind::Number, Value::F64(0.0))];
                world
                    .declare(&format!("T{n}"), "", number)
                    .expect("declared");
            }
            for set in 0..1u32 << types {
                let entity = world.spawn(Counter { count: 0 });
                for n in (0..types).filter(|n| set >> n & 1 == 1) {
                    world.add_default(entity, &format!("T{n}")).expect("added");
                }
            }
            let counter = world.spawn(Counter { count: 0 });
            world.add_default(counter, "Note").expect("added");
            let line = world.spawn(Belt::default());
            let mut host = modded(&["write:Counter", "write:Belt", "write:Note"], 1 << 30);
            let text = "local counter, line, writes = ...\n\
                        local Counter = gg.component(\"Counter\")\n\
                        local Belt = gg.component(\"Belt\")\n\
                        local Note = gg.component(\"Note\")\n\
                        for i = 1, writes do\n\
                            counter[Counter.count] = i\n\
                            line[Belt.length] = 2048 + 64 * i\n\
                            counter[Note.s] = string.rep(\"x\", i % 7)\n\
                        end";
            let args = (handle(counter.to_bits()), handle(line.to_bits()), writes);
            let room = &host.shared.room;
            let before = (room.searched(), room.measures());
            called::<()>(&mut host, &mut world, text, args).expect("written");
            let room = &host.shared.room;
            (
                world.tables().len() as u64,
                room.searched() - before.0,
                room.measures() - before.1,
            )
        };
        for types in [0, 12] {
            let (tables, searched_once, measured_once) = searched(types, 1);
            assert_eq!(
                (searched_once, measured_once),
                (tables, 1),
                "{types} types: a search and a measure as it first adds"
            );
            assert_eq!(
                searched(types, 1000),
                (tables, searched_once, measured_once),
                "{types} types: a thousand writes of each kind search and measure as one does"
            );
        }
        assert!(searched(12, 1).0 > 4096);
    }

    /// The slots of `world`'s `Rewind`'s ring, and what the world and the ring's copies measure
    /// together, spare slots included.
    fn with_ring(world: &World) -> (usize, u64) {
        let measured = |world: &World| world.measure(&mut Measured::default());
        let copies = crate::rewind::copies(world);
        let ring = copies.fold((0, 0), |(slots, ring), copy| {
            (slots + 1, ring + measured(copy))
        });
        (ring.0, measured(world) + ring.1)
    }

    /// A `Rewind`'s copies count until its ring drops them. A mod's call that lowers the seconds,
    /// or takes the `Rewind` away, leaves the copies in the ring until the next tick. Every run
    /// until then counts them, though it measures the world after the call. So right after each
    /// fill, the world and a ring of 32 copies of a world of about a 40th of the room fit the room
    /// together.
    #[test]
    fn a_rewind_s_copies_count_until_its_ring_drops_them() {
        let mut world = World::default();
        world.register_all::<(Name, Rewind)>().expect("described");
        for _ in 0..40 {
            world.spawn(Name("x".repeat(2_500)));
        }
        // Names of 16 KiB in a room of 4 MiB, so a fill's spawns pay their names within a budget.
        let room = 4 << 20;
        let mut host = modded(&["read:Rewind", "write:Rewind", "write:Name"], room);
        let spawn = "return gg.spawn({ Rewind = { seconds = 0.5 } })";
        let rewind: Lua_ = called(&mut host, &mut world, spawn, ()).expect("spawned");
        for _ in 0..40 {
            crate::step_rewind(&mut world);
        }
        let (slots, held) = with_ring(&world);
        assert_eq!(slots, 32, "half a second of copies");
        assert!(held > room * 3 / 4, "{held} in {room}");
        let fill = "local made = 0\n\
                    while pcall(gg.spawn, { Name = string.rep(\"y\", 16384) }) do\n\
                        made += 1\n\
                    end\n\
                    return made";
        let lower =
            format!("local rewind = ...\nrewind[gg.component(\"Rewind\").seconds] = 0\n{fill}");
        // The run that lowers the seconds first, and a later run in the same tick.
        let _: u32 = called(&mut host, &mut world, &lower, rewind.clone()).expect("filled");
        let _: u32 = called(&mut host, &mut world, fill, ()).expect("filled");
        let (slots, held) = with_ring(&world);
        assert_eq!(slots, 32, "the copies stay until the next tick");
        assert!(held <= room, "{held} in {room}, the seconds lowered");
        crate::step_rewind(&mut world);
        let made: u32 = called(&mut host, &mut world, fill, ()).expect("filled");
        let (slots, held) = with_ring(&world);
        assert_eq!(slots, 1, "a copy");
        assert!(made > 16, "{made} names of 16 KiB");
        assert!(held <= room, "{held} in {room}, a copy kept");
        crate::step_rewind(&mut world);
        let remove = format!("local rewind = ...\ngg.remove(rewind, \"Rewind\")\n{fill}");
        let _: u32 = called(&mut host, &mut world, &remove, rewind).expect("filled");
        let (slots, held) = with_ring(&world);
        assert_eq!(slots, 1, "the copy stays until the next tick");
        assert!(held <= room, "{held} in {room}, the `Rewind` taken away");
        crate::step_rewind(&mut world);
        let more: u32 = called(&mut host, &mut world, fill, ()).expect("filled");
        let (slots, held) = with_ring(&world);
        assert_eq!(slots, 0, "no copy without a `Rewind`");
        assert!(more > 16, "{more} names of 16 KiB more");
        assert!(held <= room, "{held} in {room}, none kept");
    }

    /// A mod's call that keeps more copies of the world lets go of the `Rewind`'s ring, whose
    /// copies hold worlds within the room that fewer copies left. So a mod that, each tick, empties
    /// its names, keeps a tick more and fills the world again to its new room leaves the world and
    /// the ring within the room at every tick. Kept, the ring would hold each older, larger world,
    /// past the room by the fifth tick. A `Rewind` given or spawned lets go of it too.
    #[test]
    fn a_mod_s_raise_of_a_rewind_s_copies_lets_go_of_its_ring() {
        let mut world = World::default();
        world.register_all::<(Name, Rewind)>().expect("described");
        let rewind = Rewind {
            seconds: crate::Tick::SECONDS,
            ..Rewind::default()
        };
        let rewind = world.spawn(rewind);
        let named: Vec<Entity> = (0..160).map(|_| world.spawn(Name(String::new()))).collect();
        let room = 4 << 20;
        let grant = ["read:Rewind", "write:Rewind", "read:Name", "write:Name"];
        let mut host = modded(&grant, room);
        let names = named.iter().map(|name| handle(name.to_bits()));
        let names = host.lua.create_sequence_from(names).expect("a table");
        let raise = "local rewind, names = ...\n\
                     local Rewind = gg.component(\"Rewind\")\n\
                     local Name = gg.component(\"Name\")[\"0\"]\n\
                     for _, name in names do name[Name] = \"\" end\n\
                     rewind[Rewind.seconds] = rewind[Rewind.seconds] + 1 / 64\n\
                     local text = string.rep(\"y\", 16384)\n\
                     local filled = 0\n\
                     for _, name in names do\n\
                         if not pcall(function() name[Name] = text end) then break end\n\
                         filled += 1\n\
                     end\n\
                     return filled";
        for tick in 1..=32 {
            crate::step_rewind(&mut world);
            let args = (handle(rewind.to_bits()), names.clone());
            let filled: u32 = called(&mut host, &mut world, raise, args).expect("ran");
            assert!(filled > 0, "tick {tick}: room for a name");
            let (_, held) = with_ring(&world);
            assert!(held <= room, "tick {tick}: {held} in {room}");
        }
        let seconds = world.get::<Rewind>(rewind).expect("a `Rewind`").seconds;
        assert_eq!(seconds, 33.0 * crate::Tick::SECONDS, "each raise passed");
        let empty = "local named, names = ...\n\
                     local Name = gg.component(\"Name\")[\"0\"]\n\
                     for _, name in names do name[Name] = \"\" end\n";
        for adds in [
            "gg.add(named, \"Rewind\", { seconds = 0.25 })",
            "gg.spawn({ Rewind = { seconds = 0.25 } })",
        ] {
            crate::step_rewind(&mut world);
            assert_eq!(with_ring(&world).0, 1, "a copy kept");
            let text = format!("{empty}{adds}");
            let args = (handle(named[0].to_bits()), names.clone());
            called::<()>(&mut host, &mut world, &text, args).expect(adds);
            assert_eq!(with_ring(&world).0, 0, "{adds}: let go of");
        }
    }

    /// A mod's write of a `Rewind`'s number that keeps fewer copies of the world, or no more,
    /// passes where the world has no room, as a write that makes less does. Its `action` counts
    /// like any text. A game's 10 s `Rewind` counts a world of 34 KB past a room of 16 MiB, so a
    /// mod's sound and a longer `action` are refused. Yet its run lowers the seconds, sets
    /// `rewinding` and shortens the `action`.
    #[test]
    fn a_mod_s_writes_that_keep_fewer_copies_pass_in_a_full_world() {
        let mut world = World::default();
        world.register_all::<(Name, Rewind)>().expect("described");
        for _ in 0..8 {
            world.spawn(Name("x".repeat(4096)));
        }
        let rewind = world.spawn(Rewind::default());
        let mut host = modded(&["read:Rewind", "write:Rewind"], 16 << 20);
        let held = handle(rewind.to_bits());
        let longer = "local rewind = ...\n\
                      rewind[gg.component(\"Rewind\").action] = \"Rewind back\"";
        let ran = called::<()>(&mut host, &mut world, longer, held);
        assert_eq!(
            code_of(&ran),
            Some("script.world_full"),
            "a longer `action`"
        );
        let writes = "local rewind = ...\n\
                      local Rewind = gg.component(\"Rewind\")\n\
                      local played = pcall(gg.play_sound, \"chime\")\n\
                      rewind[Rewind.seconds] = 0.5\n\
                      rewind[Rewind.rewinding] = true\n\
                      rewind[Rewind.action] = \"Back\"\n\
                      return played, rewind[Rewind.seconds], rewind[Rewind.rewinding], \
                          rewind[Rewind.action]";
        let ran: (bool, f32, bool, String) =
            called(&mut host, &mut world, writes, held).expect("written");
        assert_eq!(
            ran,
            (false, 0.5, true, "Back".to_owned()),
            "the sound refused, the writes kept"
        );
    }

    /// A mod's call that takes away, or sets again what's there, counts nothing, so it passes
    /// where the world has no room: a floor taken up, by nil or a space, or laid over another, and
    /// a tile world's tile set where it holds an edit. A floor laid where none is fails.
    #[test]
    fn a_mod_s_calls_that_take_away_pass_in_a_full_world() {
        let mut world = World::default();
        let registered = world.register_all::<(Transform, TileWorld)>();
        registered.expect("described");
        let mut tiles = TileWorld::default();
        for column in 0..3 {
            tiles.set_floor([column, 0], Some('.'));
        }
        tiles.set_made(None, [0, 1], '#');
        world.spawn((Transform::IDENTITY, tiles));
        let mut host = modded(&["write:TileWorld", "write:TileMap"], 0);
        for call in [
            "return gg.set_floor(vector.create(0.5, -0.5, 0), nil)",
            "return gg.set_floor(vector.create(1.5, -0.5, 0), \" \")",
            "return gg.set_floor(vector.create(2.5, -0.5, 0), \",\")",
            "return gg.set_tile(vector.create(0.5, -1.5, 0), \" \")",
        ] {
            let changed: bool = called(&mut host, &mut world, call, ()).expect(call);
            assert!(changed, "{call}");
        }
        let tiles = world.query::<&TileWorld>().next().expect("a tile world");
        let floors = [0, 1, 2].map(|column| tiles.floor([column, 0]));
        assert_eq!(floors, [None, None, Some(',')]);
        assert!(tiles.edits.is_empty(), "the tile set back");
        let laid = "gg.set_floor(vector.create(3.5, -0.5, 0), \".\")";
        let ran = called::<()>(&mut host, &mut world, laid, ());
        assert_eq!(code_of(&ran), Some("script.world_full"), "a floor laid");
    }

    /// A scene change the engine refuses leaves the world a record of it, which each of a
    /// `Rewind`'s copies holds: the path's first 64 bytes, there and in the message, and the
    /// message's first 4,096. So a mod's path of 0.9 MiB each tick, missing or not a path, which
    /// the room holds as it's asked, leaves the world and its copies within the room once refused.
    /// Each line logged of it quotes 64 bytes of the path.
    #[test]
    fn refused_scene_paths_leave_the_world_and_its_copies_within_the_room() {
        let dir = Scratch::new("luau-room-scenes");
        let mut cx = Context::seeded(1).root(&dir.0);
        let rewind = Rewind {
            seconds: 0.25,
            ..Rewind::default()
        };
        cx.world_mut().spawn(rewind);
        let room = 16 << 20;
        let mut host = modded(&["write"], room);
        let ask = "local tick = ...\n\
                   local path = string.rep(\"x\", 943718)\n\
                   gg.change_scene(if tick % 2 == 0 then path else path .. \"/..\")";
        let logged = crate::testing::logged();
        for tick in 0..24 {
            crate::step_rewind(cx.world_mut());
            called::<()>(&mut host, cx.world_mut(), ask, tick).expect("asked");
            cx.change_asked_scene();
            cx.confirm_scene();
        }
        // The refusal's debug line has no code.
        let codes: Vec<String> = logged
            .codes
            .try_iter()
            .filter(|code| !code.is_empty())
            .collect();
        let refused = ["scene.not_found", "scene.bad_path"].repeat(12);
        assert_eq!(codes, refused, "logged once a tick");
        let largest = logged.bytes.try_iter().max().unwrap_or(0);
        assert!(largest < 1 << 10, "a line of {largest} bytes");
        let held = |world: &World| world.measure(&mut Measured::default()) + world.refused_bytes();
        let world = cx.world();
        let copies = crate::rewind::copies(world);
        let ring = copies.fold((0, 0), |(slots, ring), copy| (slots + 1, ring + held(copy)));
        assert_eq!(ring.0, 16, "a quarter of a second of copies");
        let all = held(world) + ring.1;
        assert!(all <= room, "{all} in {room}");
    }

    /// A mod's sounds and music count their names against the world's room before the world's
    /// queue holds them, as events do, and a measure counts what the queue holds. So a mod's loop
    /// of sounds with a large name fails with `script.world_full`, and the queue stays within the
    /// room, though a mod needs no grant to play a sound.
    #[test]
    fn a_mod_s_sounds_count_against_the_room() {
        let mut world = World::default();
        // Names of 64 KiB in a room of 1 MiB, so the loop's calls pay their names within a budget.
        let room = 1 << 20;
        let mut host = modded(&[], room);
        // Past the VM's 1,024 names, each call copies its name.
        let loop_ = "for i = 1, 1100 do gg.play_sound(\"n\" .. i) end\n\
                     local name = string.rep(\"x\", 65536)\n\
                     local played = 0\n\
                     for _ = 1, 96 do\n\
                         if not pcall(gg.play_sound, name) then break end\n\
                         played += 1\n\
                     end\n\
                     return played";
        let played: u32 = called(&mut host, &mut world, loop_, ()).expect("ran");
        assert!(played > 8 && played < 16, "{played} of 64 KiB in 1 MiB");
        let queued = world.resource::<Queue>().expect("queued");
        let held: usize = queued.named().map(|(name, _)| name.len()).sum();
        assert!(held as u64 <= room, "{held}");
        for more in [
            "gg.play_sound(string.rep(\"y\", 1048576))",
            "gg.play_music(string.rep(\"z\", 1048576))",
        ] {
            let ran = called::<()>(&mut host, &mut world, more, ());
            assert_eq!(code_of(&ran), Some("script.world_full"), "{more}");
        }
    }

    /// A mod's strike counts the `SwarmHit` events it sends before it strikes, so a loop of strikes
    /// fills the world's events no further than its room.
    #[test]
    fn a_mod_s_strikes_count_the_events_they_send() {
        let mut world = World::default();
        world
            .register_all::<(Transform, Swarmer2D)>()
            .expect("described");
        let swarmer = Swarmer2D {
            events: true,
            ..Swarmer2D::default()
        };
        let by = world.spawn((Transform::IDENTITY, swarmer));
        for _ in 0..63 {
            world.spawn((Transform::IDENTITY, swarmer));
        }
        let before = world.measure(&mut Measured::default());
        let room = before + (256 << 10);
        let mut host = modded(&["write:Swarmer2D"], room);
        let strikes = "local by = ...\n\
                       local struck = 0\n\
                       for _ = 1, 1000 do\n\
                           if not pcall(gg.strike, vector.create(0, 0, 0), 1, 0, 0, by) then\n\
                               break\n\
                           end\n\
                           struck += 1\n\
                       end\n\
                       return struck";
        let struck: u64 =
            called(&mut host, &mut world, strikes, handle(by.to_bits())).expect("ran");
        assert!(struck > 0 && struck < 10, "{struck} strikes of 64 hits");
        let sent = world.measure(&mut Measured::default()) - before;
        assert!(sent <= struck * 64 * crate::horde::HIT_BYTES, "{sent}");
        assert!(
            sent > (struck - 1) * 64 * (crate::horde::HIT_BYTES / 2),
            "{sent}"
        );
        assert!(before + sent <= room);
    }

    /// A hive whose prefab spawns itself counts the swarmers its spawners keep the world to, each
    /// an instance of it, since the world's swarmers hold them all to the most of their `most`s. So
    /// a game holding one leaves mods room, as one holding a spawner keeping none does.
    #[test]
    fn a_hive_that_spawns_itself_leaves_mods_room() {
        let mut world = World::default();
        let registered = world.register_all::<(Transform, SwarmSpawner2D, Swarmer2D, Name)>();
        registered.expect("described");
        let hive = "(entities: {\"0000000000000a01\": (Swarmer2D: (), \
                    SwarmSpawner2D: (prefab: Some(\"hive.prefab\"), most: 4, rate: 640.0))})\n";
        let outer = "(entities: {\"0000000000000a01\": (Name: (\"outer\"), \
                     SwarmSpawner2D: (prefab: Some(\"hive.prefab\"), most: 0))})\n";
        let assets = world.assets_mut();
        let [hive, outer] = [("hive.prefab", hive), ("outer.prefab", outer)]
            .map(|(path, text)| assets.add_prefab(path.into(), path.into(), Some(text.into())));
        let spawners = [(hive, 4), (outer, 2), (hive, 0)].map(|(prefab, most)| SwarmSpawner2D {
            prefab: Some(prefab),
            most,
            rate: 640.0,
            ..SwarmSpawner2D::default()
        });
        for spawner in spawners {
            world.spawn((Transform::IDENTITY, spawner));
        }
        let room = 1 << 20;
        assert!(world.measure(&mut Measured::default()) < room / 8);
        let mut host = modded(&["write:Name"], room);
        let named = "gg.spawn({ Name = \"x\" })";
        called::<()>(&mut host, &mut world, named, ()).expect("room for a mod");
        for _ in 0..64 {
            crate::step_physics(&mut world);
        }
        assert_eq!(world.query::<&Swarmer2D>().count(), 4, "the hive keeps 4");
        assert!(world.measure(&mut Measured::default()) < room / 2);
        called::<()>(&mut host, &mut world, named, ()).expect("room for a mod still");
    }
}
