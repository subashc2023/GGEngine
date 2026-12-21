//! Pipes and power as networks: pieces that reach each other form a network, which a tick solves
//! as a whole, so a tick costs the networks, not the pieces.
//!
//! A piece that joins joins the networks it reaches, and a piece that leaves or moves checks its
//! old neighbors and floods only what split off; other networks stay as they are. Between, the
//! pieces' flows are summed per network and kept up to date from the pieces that changed. Each
//! network's state is a component on an entity of its own, which the step makes and despawns, so
//! the hash, snapshots, peers and scenes carry it like any other.

use std::marker::PhantomData;

use gg_core::math::DVec2;
use gg_world::WorldInternal;

use crate::ecs::{ComponentId, RUN, Table, Writable};
use crate::{Component, Entity, EntityId, Parent, Reflect, Transform, World, WorldChunks};

/// A piece of pipe: it holds fluid, and a pump or drain moves fluid in or out of its network.
///
/// - **Connecting.** Pipes connect where one's middle is within the other's `reach`, and they carry
///   the same `fluid`. The default reach, 1, joins pipes on tiles side by side, not corner to
///   corner. Connected pipes form a network, whose state is a [`PipeNetwork`] on an entity of its
///   own, which `network` names. Only root entities with a [`Transform`] connect.
/// - **The model.** A network's fluid is one pool, shared by its pipes in proportion to their
///   capacities, as Factorio 2.0's fluid segments are. Each tick, its pumps' flow goes in, up to its
///   room, then its drains' flow comes out, up to what it holds. Drains short of fluid share what
///   there is in proportion to their flows: [`PipeNetwork::satisfied`] says what share.
/// - **Splitting and joining.** A network that splits shares its fluid among the parts in
///   proportion to their capacities, rounded down, the rest going to the part with its least ID.
///   Networks that join pool theirs. A pipe taken away leaves its fluid to the pipes left, and
///   fluid past their capacity is lost.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Pipe {
    /// Units of fluid it holds when full.
    #[reflect(default = 100)]
    pub capacity: u32,
    /// Its fluid, the game's number: pipes of other fluids don't connect.
    pub fluid: u32,
    /// Units a tick it pumps into its network, or drains from it while negative.
    pub flow: i32,
    /// How far it reaches, in units.
    #[reflect(min = 0.0, default = 1.0)]
    pub reach: f32,
    /// The entity of its network's [`PipeNetwork`], which [`step_networks`] sets.
    pub network: Option<Entity>,
}

/// A network of [`Pipe`]s: what it holds, and how its last tick went. [`step_networks`] makes it,
/// on an entity of its own, and sets every field. Its `contents` are its state; the rest follow
/// from its pipes.
#[derive(Clone, Debug, Default, PartialEq, Component)]
pub struct PipeNetwork {
    /// Its pipes' fluid.
    pub fluid: u32,
    /// Units of fluid it holds. A change by code or a tool pours fluid in or out; what's past its
    /// capacity spills at the next tick.
    pub contents: u64,
    /// Units it holds when full: its pipes' capacities summed.
    pub capacity: u64,
    /// How many pipes it has.
    pub pieces: u32,
    /// The share of its pumps' flow that went in at the last tick; 1 without pumps.
    pub supplied: f32,
    /// The share of its drains' flow that came out at the last tick; 1 without drains.
    pub satisfied: f32,
}

/// A piece of a power network: a producer, a consumer, a pole, or any of them at once.
///
/// - **Connecting.** Pieces connect where one's middle is within the other's `reach`: a pole with a
///   long reach joins the machines round it, and poles join each other. Connected pieces form a
///   network, whose state is a [`PowerNetwork`] on an entity of its own, which `network` names.
///   Only root entities with a [`Transform`] connect.
/// - **The model.** Each tick, a network's producers make what they `produce` and its consumers
///   ask what they `consume`. Consumers get the share of their ask that production covers,
///   [`PowerNetwork::satisfied`], and producers run at the share asked of them,
///   [`PowerNetwork::load`]. Nothing is stored.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Power {
    /// Watts it makes.
    pub produce: u32,
    /// Watts it asks for.
    pub consume: u32,
    /// How far it reaches, in units.
    #[reflect(min = 0.0, default = 1.0)]
    pub reach: f32,
    /// The entity of its network's [`PowerNetwork`], which [`step_networks`] sets.
    pub network: Option<Entity>,
}

/// A network of [`Power`] pieces, and how its last tick went. [`step_networks`] makes it, on an
/// entity of its own, and sets every field from its pieces.
#[derive(Clone, Debug, Default, PartialEq, Component)]
pub struct PowerNetwork {
    /// Watts its producers make.
    pub produce: u64,
    /// Watts its consumers ask for.
    pub consume: u64,
    /// How many pieces it has.
    pub pieces: u32,
    /// The share of its consumers' ask that production covers: 1 when it covers it all, or
    /// nothing is asked.
    pub satisfied: f32,
    /// The share of its producers' output asked for: 0 without producers.
    pub load: f32,
}

impl Default for Pipe {
    fn default() -> Self {
        Self {
            capacity: 100,
            fluid: 0,
            flow: 0,
            reach: 1.0,
            network: None,
        }
    }
}

impl Default for Power {
    fn default() -> Self {
        Self {
            produce: 0,
            consume: 0,
            reach: 1.0,
            network: None,
        }
    }
}

impl Component for Pipe {
    fn cleared() -> &'static [&'static str] {
        &["network"]
    }
}

impl Writable for Pipe {}

impl Component for Power {
    fn cleared() -> &'static [&'static str] {
        &["network"]
    }
}

impl Writable for Power {}

/// A kind of piece that forms networks.
trait Piece: Writable {
    /// The component of its networks' entities.
    type Network: Writable + Default + PartialEq;
    /// The other kind's network component, kept alive if it shares an entity or subtree.
    type OtherNetwork: Component;

    fn reach(&self) -> f32;

    /// What a piece connects by besides its place and reach: pieces of other kinds don't connect.
    fn kind(&self) -> u32;

    fn network(&self) -> Option<Entity>;

    fn set_network(&mut self, network: Option<Entity>);

    /// What its network sums of it: its capacity, what it puts in and what it takes out.
    fn sums(&self) -> [u64; 3];

    /// The state its network carries over a rebuild, such as fluid held.
    fn held(network: &Self::Network) -> u64;

    /// Sets `network` from its pieces' `kind`, `count` and `sums`, and solves a tick of the flows
    /// in `sums`. It starts from `held`, carried over from the networks before, if given, else
    /// from what `network` holds.
    fn solve(network: &mut Self::Network, kind: u32, count: u32, sums: [u64; 3], held: Option<u64>);
}

impl Piece for Pipe {
    type Network = PipeNetwork;
    type OtherNetwork = PowerNetwork;

    fn reach(&self) -> f32 {
        self.reach
    }

    fn kind(&self) -> u32 {
        self.fluid
    }

    fn network(&self) -> Option<Entity> {
        self.network
    }

    fn set_network(&mut self, network: Option<Entity>) {
        self.network = network;
    }

    fn sums(&self) -> [u64; 3] {
        let flow = u64::from(self.flow.unsigned_abs());
        match self.flow >= 0 {
            true => [u64::from(self.capacity), flow, 0],
            false => [u64::from(self.capacity), 0, flow],
        }
    }

    fn held(network: &PipeNetwork) -> u64 {
        network.contents
    }

    fn solve(
        network: &mut PipeNetwork,
        fluid: u32,
        pieces: u32,
        sums: [u64; 3],
        held: Option<u64>,
    ) {
        let [capacity, pumped, drained] = sums;
        // Past capacity spills, so a network made afresh holds what one kept holds.
        let mut contents = held.unwrap_or(network.contents).min(capacity);
        let added = pumped.min(capacity.saturating_sub(contents));
        contents += added;
        let taken = drained.min(contents);
        contents -= taken;
        *network = PipeNetwork {
            fluid,
            contents,
            capacity,
            pieces,
            supplied: share(added, pumped),
            satisfied: share(taken, drained),
        };
    }
}

impl Piece for Power {
    type Network = PowerNetwork;
    type OtherNetwork = PipeNetwork;

    fn reach(&self) -> f32 {
        self.reach
    }

    fn kind(&self) -> u32 {
        0
    }

    fn network(&self) -> Option<Entity> {
        self.network
    }

    fn set_network(&mut self, network: Option<Entity>) {
        self.network = network;
    }

    fn sums(&self) -> [u64; 3] {
        [0, u64::from(self.produce), u64::from(self.consume)]
    }

    fn held(_: &PowerNetwork) -> u64 {
        0
    }

    fn solve(network: &mut PowerNetwork, _: u32, pieces: u32, sums: [u64; 3], _: Option<u64>) {
        let [_, produce, consume] = sums;
        *network = PowerNetwork {
            produce,
            consume,
            pieces,
            satisfied: share(produce, consume),
            load: if produce == 0 {
                0.0
            } else {
                share(consume, produce)
            },
        };
    }
}

/// `part` over `whole`, at most 1; 1 for a whole of 0.
fn share(part: u64, whole: u64) -> f32 {
    match whole {
        0 => 1.0,
        _ => (part.min(whole) as f64 / whole as f64) as f32,
    }
}

/// Steps every network of [`Pipe`]s and of [`Power`] once: brings the networks up to date with the
/// pieces that joined, left, moved or changed what they connect to, then solves each network's tick.
///
/// A tick costs the networks, and what changed since the last:
///
/// - A piece new or moved costs the pieces within the widest reach any indexed piece has had since
///   every network was last made afresh, and joins the networks it reaches whole.
/// - A piece gone or moved searches from its old neighbors in lockstep and floods only the parts
///   that split off, or the network whole when its least ID leaves or moves or many frontiers open.
/// - Networks joined into one cost the pieces of all but the one of least ID: each names the
///   network it's in now.
/// - A world copied, restored or loaded makes every network afresh once, which costs every piece of
///   the kind.
///
/// Pieces find which reach which through their [`ChunkIndex`](crate::ChunkIndex). Networks go in
/// order of their pieces' least ID, and those made spawn their entities in that order, so every run
/// and peer steps alike, and networks kept by changes equal networks made afresh. The world keeps
/// what it knows as resources whose copies are empty: a restored world looks at every piece once,
/// and finds the networks its pieces name.
pub fn step_networks(world: &mut World) {
    let _zone = gg_core::zone!();
    step::<Pipe>(world);
    step::<Power>(world);
}

fn step<P: Piece>(world: &mut World) {
    let has_pieces = world
        .component::<P>()
        .is_some_and(|id| world.rows_of(id) > 0);
    if world.resource::<Networks<P>>().is_none() {
        if !has_pieces {
            let has_networks = world
                .component::<P::Network>()
                .is_some_and(|id| world.rows_of(id) > 0);
            if has_networks {
                let mut gone: Vec<(EntityId, Entity)> = world
                    .query::<(Entity, &P::Network)>()
                    .map(|(entity, _)| (world.id(entity).expect("alive"), entity))
                    .collect();
                gone.sort_unstable_by_key(|&(id, _)| id);
                let mut ours = Vec::new();
                let mut remove_only = Vec::new();
                let mut despawning = Vec::new();
                let mut unparent = Vec::new();
                cleanup_unkept::<P>(
                    world,
                    &gone,
                    &mut ours,
                    &mut remove_only,
                    &mut despawning,
                    &mut unparent,
                );
            }
            return;
        }
        world.insert_resource(Networks::<P>::default());
    }
    // The index, brought up to date before the networks take the world, finds who reaches whom.
    world.chunk_index::<P>();
    let looked = world.resource_scope(|world, networks: &mut Networks<P>| {
        let looked = networks.update(world);
        networks.solve(world);
        looked
    });
    if looked == Some(true) {
        // Marks from here on are past the tick the pieces were looked at.
        world.advance();
    }
}

/// Cleans up unkept `P::Network` entities in `gone` (sorted by ID): strips `P::Network` instead of
/// despawning entities that also hold `P::OtherNetwork`, and detaches any surviving `P::Network`
/// or `P::OtherNetwork` descendant before despawning the remaining unkept entities.
fn cleanup_unkept<P: Piece>(
    world: &mut World,
    gone: &[(EntityId, Entity)],
    ours: &mut Vec<Entity>,
    remove_only: &mut Vec<Entity>,
    despawning: &mut Vec<Entity>,
    unparent: &mut Vec<(EntityId, Entity)>,
) {
    if gone.is_empty() {
        return;
    }
    remove_only.clear();
    despawning.clear();
    for &(_, entity) in gone {
        if !world.contains(entity) {
            continue;
        }
        if world.get::<P::OtherNetwork>(entity).is_some() {
            remove_only.push(entity);
        } else {
            despawning.push(entity);
        }
    }
    if !despawning.is_empty() {
        ours.clear();
        ours.resize(world.slots(), Entity::DEAD);
        for &entity in despawning.iter() {
            ours[entity.slot()] = entity;
        }
        unparent.clear();
        let check = |entity: Entity, unparent: &mut Vec<(EntityId, Entity)>| {
            if ours.get(entity.slot()) == Some(&entity) {
                return;
            }
            let mut cur = entity;
            while let Ok(Some(parent)) = world.parent(cur) {
                if ours.get(parent.slot()) == Some(&parent) {
                    unparent.push((world.id(entity).expect("alive"), entity));
                    break;
                }
                if world.get::<P::Network>(parent).is_some()
                    || world.get::<P::OtherNetwork>(parent).is_some()
                {
                    break;
                }
                cur = parent;
            }
        };
        if world.component::<P::Network>().is_some() {
            for (entity, _) in world.query::<(Entity, &P::Network)>() {
                check(entity, unparent);
            }
        }
        if world.component::<P::OtherNetwork>().is_some() {
            for (entity, _) in world.query::<(Entity, &P::OtherNetwork)>() {
                check(entity, unparent);
            }
        }
        unparent.sort_unstable_by_key(|&(id, _)| id);
        unparent.dedup_by_key(|&mut (id, _)| id);
        for &(_, entity) in unparent.iter() {
            world.set_parent(entity, None).expect("alive");
        }
    }
    for &entity in remove_only.iter() {
        if world.contains(entity) {
            world.remove::<P::Network>(entity).expect("alive");
        }
    }
    for &entity in despawning.iter() {
        // A parent despawned first took its children along.
        if world.contains(entity) {
            world.despawn(entity).expect("alive");
        }
    }
}

/// The most distinct neighbor frontiers searched in lockstep before flooding a network whole.
const MAX_LOCAL_FRONTIERS: usize = 64;

/// What [`step_networks`] knows of a world's networks of one kind of piece, and a change's scratch,
/// kept for its memory.
struct Networks<P> {
    /// The serial of the world looked at, and its change tick when last looked.
    seen: Option<(u64, u64)>,
    /// Each slot's piece, by slot.
    pieces: Vec<Kept>,
    /// The networks, by handle. A free handle's entity is [`Entity::DEAD`]. Handles are this
    /// resource's own: nothing in the world depends on them.
    networks: Vec<Network>,
    free: Vec<u32>,
    /// Each network's handle, by its entity's slot; stale where `networks` names another entity.
    handles: Vec<u32>,
    /// Each table of pieces' entities when last looked at, by table index. Taking a row out moves
    /// the last row into its place without marking it, so a row whose entity differs is looked at
    /// again.
    tables: Vec<Vec<Entity>>,
    /// Entities whose rows hold others since the last look, to see whether they're still pieces.
    left: Vec<Entity>,
    /// Pieces new or moved since the last look, and pieces kept that are gone.
    changed: Vec<Entity>,
    gone_pieces: Vec<Entity>,
    /// How many pieces there are.
    count: usize,
    /// The most reach of any indexed piece since the last rebuild, or more: how far a piece new or
    /// moved looks for indexed pieces that reach it.
    most: f64,
    /// The pieces the index doesn't hold, past `i32`'s chunks or at a NaN, as of the last look. No
    /// look finds them, but theirs can find pieces it holds. Out-of-index pieces do not widen
    /// `most`, because the index can't return them; a look for pieces that reach another checks
    /// each directly.
    outside: Vec<Entity>,
    /// Rebuilds of every network and the pieces changes flooded, for tests; and the changes, whose
    /// count stamps the networks each touched.
    rebuilt: u64,
    flooded: u64,
    changes: u64,
    /// A rebuild's or a change's pieces, and the networks a change joins whole, by ID.
    found: Vec<Found>,
    /// Their sets: each found's parent, by index in `found`.
    parents: Vec<u32>,
    /// The index in `found` of each slot's piece; stale where `found` holds another entity there.
    at: Vec<u32>,
    /// The found, by set, each set's by ID, and where each set starts in it.
    members: Vec<u32>,
    starts: Vec<u32>,
    /// The networks before, and the index of each among them by its entity's slot; stale where
    /// `olds` holds another entity there.
    olds: Vec<Old>,
    old_at: Vec<u32>,
    /// The networks a change touched, by handle, and those made, by handle in order of their least
    /// ID, with what each carries over.
    touched: Vec<u32>,
    made: Vec<u32>,
    carried: Vec<u64>,
    /// A rebuild's networks by their entities' slots, and the entities with a network component
    /// that no network holds, by ID.
    ours: Vec<Entity>,
    gone: Vec<(EntityId, Entity)>,
    /// Reusable scratch for [`cleanup_unkept`].
    remove_only: Vec<Entity>,
    despawning: Vec<Entity>,
    unparent: Vec<(EntityId, Entity)>,
    /// The pieces near one.
    near: Vec<Entity>,
    /// Pieces leaving a network in the current change, sorted by network handle.
    leaving: Vec<Leaving>,
    /// Nodes visited by the current local BFS.
    bfs_nodes: Vec<BfsNode>,
    /// Frontier components of the current local BFS.
    bfs_comps: Vec<BfsComp>,
    /// Components whose BFS queues emptied while another component remained active.
    bfs_exhausted: Vec<u32>,
    /// Component owning each visited slot during a local BFS; `u32::MAX` when unvisited.
    bfs_owner: Vec<u32>,
    kind: PhantomData<fn() -> P>,
}

/// A piece leaving a network during a change: gone, or moved or changed in reach or kind.
#[derive(Clone, Copy)]
struct Leaving {
    network: u32,
    id: EntityId,
    at: DVec2,
    reach: f32,
    moved: bool,
}

/// A node visited during a local multi-source BFS over a network's surviving pieces.
#[derive(Clone, Copy)]
struct BfsNode {
    entity: Entity,
    /// Next node in this component's BFS queue, or `u32::MAX`.
    q_next: u32,
    /// Next node in this component's visited list, or `u32::MAX`.
    v_next: u32,
}

/// A frontier component in the local lockstep multi-source BFS.
#[derive(Clone, Copy)]
struct BfsComp {
    parent: u32,
    active: bool,
    contains_least: bool,
    head_q: u32,
    tail_q: u32,
    head_v: u32,
    tail_v: u32,
}

/// A piece as last looked at.
#[derive(Clone, Copy)]
struct Kept {
    /// The piece, or [`Entity::DEAD`] once gone.
    entity: Entity,
    /// The piece's ID, kept so it remains readable even after the entity is despawned.
    id: EntityId,
    at: DVec2,
    reach: u32,
    kind: u32,
    sums: [u64; 3],
    /// Its network's handle.
    network: u32,
    /// The slot of the previous piece of its network, or `u32::MAX`.
    prev: u32,
    /// The slot of the next piece of its network, or `u32::MAX`.
    next: u32,
}

impl Kept {
    fn none() -> Self {
        Self {
            entity: Entity::DEAD,
            id: EntityId::new(1).expect("not zero"),
            at: DVec2::ZERO,
            reach: 0,
            kind: 0,
            sums: [0; 3],
            network: u32::MAX,
            prev: u32::MAX,
            next: u32::MAX,
        }
    }
}

/// A network: its entity, and its pieces' count, sums and least ID.
#[derive(Clone, Copy)]
struct Network {
    entity: Entity,
    kind: u32,
    pieces: u32,
    sums: [u64; 3],
    least: EntityId,
    /// The slot of its first piece, or `u32::MAX`: the rest link through [`Kept::next`].
    first: u32,
    /// The change that last touched it, and its index in that change's `found` if it joins whole,
    /// else `u32::MAX`.
    touched: u64,
    found: u32,
    /// Stamped with `changes` when a moved or new piece naming this network has `id <= least`.
    must_flood: u64,
    /// Stamped with `changes` when `named_min` holds the least ID among moved or new pieces naming
    /// this network in the current change.
    named_min_stamp: u64,
    named_min: EntityId,
}

/// A piece a rebuild or a change found, or a network a change joins whole.
#[derive(Clone, Copy)]
struct Found {
    /// The piece's ID, or the network's least.
    id: EntityId,
    /// The piece, or the network's entity.
    entity: Entity,
    at: DVec2,
    reach: f32,
    kind: u32,
    sums: [u64; 3],
    /// The network its piece names, as it was, if that's there.
    was: Option<Entity>,
    /// The pieces it stands for: 1, or the network's.
    pieces: u32,
    /// The handle of the network it stands for, or `u32::MAX` for a piece.
    whole: u32,
    /// Snapshot of `networks[whole].first` for a whole network, or `u32::MAX` for a piece.
    first: u32,
    /// Whether it's new or moved, so it looks for the pieces that reach it too.
    both: bool,
    /// Its network's index in `made`.
    made: u32,
}

impl Found {
    fn piece<P: Piece>(world: &World, entity: Entity, got: &P, at: DVec2, both: bool) -> Self {
        let was = got.network();
        Self {
            id: world.id(entity).expect("a row's entity is alive"),
            entity,
            at,
            reach: got.reach(),
            kind: got.kind(),
            sums: got.sums(),
            was: was.filter(|&was| world.get::<P::Network>(was).is_some()),
            pieces: 1,
            whole: u32::MAX,
            first: u32::MAX,
            both,
            made: u32::MAX,
        }
    }
}

/// A network as it was before a rebuild or a change.
#[derive(Clone, Copy)]
struct Old {
    entity: Entity,
    /// Its handle, or `u32::MAX` in a rebuild.
    handle: u32,
    /// What it held, and its pieces' capacities now.
    held: u64,
    capacity: u64,
    /// Capacity of its pieces in the part being made. Each part rounds its share once.
    part: u64,
    /// What it gave the networks so far.
    given: u64,
    /// Index in `found` of its piece with the least ID, whose network gets the remainder.
    first: u32,
    /// Whether a network now holds its entity.
    taken: bool,
}

impl Old {
    /// The first member of this part takes the whole share from this old network.
    fn take_share(&mut self) -> u64 {
        let part = std::mem::take(&mut self.part);
        if part == 0 {
            return 0;
        }
        let share = (u128::from(self.held) * u128::from(part) / u128::from(self.capacity)) as u64;
        self.given += share;
        share
    }
}

impl<P> Default for Networks<P> {
    fn default() -> Self {
        Self {
            seen: None,
            pieces: Vec::new(),
            networks: Vec::new(),
            free: Vec::new(),
            handles: Vec::new(),
            tables: Vec::new(),
            left: Vec::new(),
            changed: Vec::new(),
            gone_pieces: Vec::new(),
            count: 0,
            most: 0.0,
            outside: Vec::new(),
            rebuilt: 0,
            flooded: 0,
            changes: 0,
            found: Vec::new(),
            parents: Vec::new(),
            at: Vec::new(),
            members: Vec::new(),
            starts: Vec::new(),
            olds: Vec::new(),
            old_at: Vec::new(),
            touched: Vec::new(),
            made: Vec::new(),
            carried: Vec::new(),
            ours: Vec::new(),
            gone: Vec::new(),
            remove_only: Vec::new(),
            despawning: Vec::new(),
            unparent: Vec::new(),
            near: Vec::new(),
            leaving: Vec::new(),
            bfs_nodes: Vec::new(),
            bfs_comps: Vec::new(),
            bfs_exhausted: Vec::new(),
            bfs_owner: Vec::new(),
            kind: PhantomData,
        }
    }
}

/// Empty: a copy looks at every piece afresh.
impl<P> Clone for Networks<P> {
    fn clone(&self) -> Self {
        Self::default()
    }

    fn clone_from(&mut self, _: &Self) {
        self.seen = None;
        self.networks.clear();
        self.free.clear();
        self.leaving.clear();
        self.bfs_nodes.clear();
        self.bfs_comps.clear();
        self.bfs_exhausted.clear();
        self.bfs_owner.clear();
        self.remove_only.clear();
        self.despawning.clear();
        self.unparent.clear();
    }
}

/// Whether `rows` are pieces: root entities with a piece and a transform.
fn holds(
    rows: &Table,
    piece: ComponentId,
    transform: ComponentId,
    parent: Option<ComponentId>,
) -> bool {
    rows.has(piece) && rows.has(transform) && !parent.is_some_and(|parent| rows.has(parent))
}

/// Pushes onto `left` each of `known`, a table's entities when last looked at, whose row holds
/// another of `entities` now. Runs alike are passed whole.
fn left_rows(known: &[Entity], entities: &[Entity], left: &mut Vec<Entity>) {
    for run in 0..known.len().div_ceil(RUN) {
        let rows = run * RUN..known.len().min((run + 1) * RUN);
        let now = rows.start.min(entities.len())..rows.end.min(entities.len());
        if known[rows.clone()] == entities[now] {
            continue;
        }
        for row in rows {
            if entities.get(row) != Some(&known[row]) {
                left.push(known[row]);
            }
        }
    }
}

impl<P: Piece> Networks<P> {
    /// Brings the networks up to date with `world`'s pieces: joins the pieces new or moved into the
    /// networks they reach, and floods again the networks pieces left, or rebuilds every network
    /// for a world it hasn't looked at. Returns whether it looked at a change.
    fn update(&mut self, world: &mut World) -> bool {
        let now = world.change_tick();
        let since = match self.seen {
            Some((serial, tick)) if serial == world.serial() => Some(tick),
            _ => None,
        };
        let columns = [
            world.component::<P>(),
            world.component::<Transform>(),
            world.component::<Parent>(),
        ];
        let [Some(piece), Some(transform), parent] = columns else {
            return false;
        };
        let mut rebuild = since.is_none();
        let mut looked = since.is_none();
        self.pieces.resize(world.slots(), Kept::none());
        self.tables.resize_with(world.tables().len(), Vec::new);
        self.left.clear();
        self.changed.clear();
        let (mut count, mut joined) = (0, 0);
        for (index, rows) in world.tables().iter().enumerate() {
            // A table's components never change, so it holds pieces always or never.
            if !holds(rows, piece, transform, parent) {
                continue;
            }
            count += rows.entities().len();
            let Some(since) = since.filter(|_| !rebuild) else {
                continue;
            };
            let entities = rows.entities();
            let known = &mut self.tables[index];
            if entities.len() != known.len() || rows.joined().since(since) {
                looked = true;
                left_rows(known, entities, &mut self.left);
                known.clear();
                known.extend_from_slice(entities);
            }
            let marks = [
                rows.joined(),
                rows.changed(piece).expect("it has pieces"),
                rows.changed(transform).expect("it has transforms"),
            ];
            if !marks.iter().any(|marks| marks.since(since)) {
                continue;
            }
            looked = true;
            let pieces = rows.column::<P>(piece).expect("it has pieces");
            let transforms = rows
                .column::<Transform>(transform)
                .expect("it has transforms");
            for row in crate::ecs::marked_since(&marks, entities.len(), since) {
                let (entity, got, at) = (entities[row], &pieces[row], &transforms[row]);
                // A piece that joined this table is one kept, moved here, or new.
                let kept = self.pieces[entity.slot()];
                if kept.entity != entity {
                    self.changed.push(entity);
                    joined += 1;
                    continue;
                }
                // Only the step names a piece's network, so another name rebuilds.
                let network = &mut self.networks[kept.network as usize];
                if got.network() != Some(network.entity) {
                    rebuild = true;
                    break;
                }
                let moved = kept.at != at.translation.truncate()
                    || kept.reach != got.reach().to_bits()
                    || kept.kind != got.kind();
                if moved {
                    self.changed.push(entity);
                    continue;
                }
                // Sums only change, so a network's are its pieces' whatever the order.
                let sums = got.sums();
                for (sum, (new, old)) in network.sums.iter_mut().zip(sums.iter().zip(kept.sums)) {
                    *sum = *sum - old + new;
                }
                self.pieces[entity.slot()].sums = sums;
            }
        }
        // A network's entity despawned, its component taken away, or another entity given one,
        // rebuilds them.
        if !rebuild {
            let live = self.networks.len() - self.free.len();
            let gone = |network: &Network| {
                network.entity != Entity::DEAD && world.get::<P::Network>(network.entity).is_none()
            };
            let held = world.component::<P::Network>();
            let held = held.map_or(0, |id| world.rows_of(id) as usize);
            rebuild = held != live || self.networks.iter().any(gone);
        }
        if !rebuild && looked {
            // The pieces gone: those kept whose rows hold others, and that are in no table of
            // pieces now.
            self.gone_pieces.clear();
            for &entity in &self.left {
                let still = world.table_row(entity).is_some_and(|(table, _)| {
                    holds(&world.tables()[table as usize], piece, transform, parent)
                });
                if self.pieces[entity.slot()].entity == entity && !still {
                    self.gone_pieces.push(entity);
                }
            }
            // Every piece now is one kept or one new, so the count says what tracking missed.
            let expected = self.count + joined - self.gone_pieces.len();
            debug_assert_eq!(count, expected, "the pieces are those kept and new");
            if count != expected {
                rebuild = true;
            } else if !self.changed.is_empty() || !self.gone_pieces.is_empty() {
                // A change that meets a piece out of its reach is made by a rebuild instead.
                rebuild = !self.rejoin(world);
                if !rebuild {
                    self.make(world, false);
                    self.count = count;
                }
            }
        }
        if rebuild {
            looked = true;
            self.find(world, piece, transform, parent);
            self.make(world, true);
        }
        if looked {
            self.seen = Some((world.serial(), now));
        }
        looked
    }

    /// Finds every piece, by ID, for a rebuild, and joins those that reach each other into sets.
    fn find(
        &mut self,
        world: &World,
        piece: ComponentId,
        transform: ComponentId,
        parent: Option<ComponentId>,
    ) {
        self.found.clear();
        for (index, rows) in world.tables().iter().enumerate() {
            let known = &mut self.tables[index];
            known.clear();
            if !holds(rows, piece, transform, parent) {
                continue;
            }
            known.extend_from_slice(rows.entities());
            let pieces = rows.column::<P>(piece).expect("it has pieces");
            let transforms = rows
                .column::<Transform>(transform)
                .expect("it has transforms");
            let rows = rows.entities().iter().zip(pieces.iter().zip(transforms));
            for (&entity, (got, at)) in rows {
                let at = at.translation.truncate();
                self.found.push(Found::piece(world, entity, got, at, false));
            }
        }
        self.found.sort_unstable_by_key(|found| found.id);
        self.count = self.found.len();
        // Only the pieces found are kept, so a piece gone since can't pass for one found.
        self.pieces.fill(Kept::none());
        let index = world.resource::<crate::ChunkIndex<P>>();
        let index = index.expect("brought up to date");
        self.outside.clear();
        self.at.resize(world.slots(), u32::MAX);
        // Size local-BFS scratch alongside `at` so the first incremental removal or move in steady
        // state never allocates.
        self.bfs_owner.resize(world.slots(), u32::MAX);
        self.bfs_nodes.reserve(self.found.len());
        self.bfs_comps.reserve(MAX_LOCAL_FRONTIERS + 1);
        self.bfs_exhausted.reserve(MAX_LOCAL_FRONTIERS);
        self.leaving.reserve(self.found.len());
        self.most = 0.0;
        for (at, found) in self.found.iter().enumerate() {
            self.at[found.entity.slot()] = at as u32;
            if index.position(found.entity).is_some() {
                let reach = f64::from(found.reach);
                if reach >= 0.0 {
                    self.most = self.most.max(reach);
                }
            } else {
                self.outside.push(found.entity);
            }
        }
        // A rebuild skips a piece only a wrong index holds.
        self.join(index);
    }

    /// Finds what a change touched, by ID, and joins those that reach each other into sets: pieces
    /// new or moved, the parts of networks that split off, and networks kept or reached whole.
    ///
    /// Returns false if it met a piece neither found nor kept, a network with surviving pieces and
    /// no old neighbors, or one of a network out of its reach, which only lost tracking or a wrong
    /// index leaves: a rebuild makes the change then.
    fn rejoin(&mut self, world: &World) -> bool {
        let _zone = gg_core::zone!("rejoin networks");
        self.changes += 1;
        self.touched.clear();
        self.found.clear();
        self.leaving.clear();
        let index = world.resource::<crate::ChunkIndex<P>>();
        let index = index.expect("brought up to date");
        self.bfs_owner.resize(world.slots(), u32::MAX);
        // Unlink pieces that left their network (gone) and pieces kept that moved or changed.
        for at in 0..self.gone_pieces.len() {
            let entity = self.gone_pieces[at];
            let kept = self.unlink_piece(entity.slot());
            self.touch(kept.network);
            self.leaving.push(Leaving {
                network: kept.network,
                id: kept.id,
                at: kept.at,
                reach: f32::from_bits(kept.reach),
                moved: false,
            });
        }
        for at in 0..self.changed.len() {
            let entity = self.changed[at];
            let slot = entity.slot();
            if self.pieces[slot].entity == entity {
                let kept = self.unlink_piece(slot);
                self.touch(kept.network);
                self.record_named(kept.network, kept.id);
                self.leaving.push(Leaving {
                    network: kept.network,
                    id: kept.id,
                    at: kept.at,
                    reach: f32::from_bits(kept.reach),
                    moved: true,
                });
            } else {
                let named = world
                    .get::<P>(entity)
                    .and_then(Piece::network)
                    .and_then(|named| self.handle(named));
                if let Some(named) = named {
                    self.touch(named);
                    let id = world.id(entity).expect("a changed piece is alive");
                    self.record_named(named, id);
                }
            }
        }
        // Prune out-of-index pieces before local BFS so only unchanged surviving pieces remain.
        let kept = &self.pieces;
        self.outside.retain(|&entity| {
            kept[entity.slot()].entity == entity && index.position(entity).is_none()
        });
        self.leaving.sort_unstable_by_key(|leaving| leaving.network);
        // Check each touched network: keep whole if still connected, unlink only split-off parts,
        // or flood whole when its least ID moves/splits or too many frontiers open.
        for at in 0..self.touched.len() {
            let handle = self.touched[at];
            let net = self.networks[handle as usize];
            if net.pieces == 0 {
                continue;
            }
            let start = self.leaving.partition_point(|l| l.network < handle);
            let mut end = start;
            while end < self.leaving.len() && self.leaving[end].network == handle {
                end += 1;
            }
            let must_flood = net.must_flood == self.changes
                || self.leaving[start..end]
                    .iter()
                    .any(|l| l.moved && l.id == net.least);
            if must_flood {
                self.flood_network(world, handle);
                continue;
            }
            if start == end {
                self.push_whole(handle);
                continue;
            }
            let lost_least = self.leaving[start..end].iter().any(|l| l.id == net.least);
            self.collect_seeds(index, handle, start, end);
            let k = self.bfs_comps.len();
            if k == 0 {
                return false;
            }
            if k == 1 {
                self.clear_bfs_owner();
                self.finish_connected(world, handle, lost_least);
            } else if k > MAX_LOCAL_FRONTIERS {
                self.clear_bfs_owner();
                self.flood_network(world, handle);
            } else {
                self.run_local_bfs(index, handle);
                self.clear_bfs_owner();
                if self.bfs_exhausted.is_empty() {
                    self.finish_connected(world, handle, lost_least);
                } else if lost_least
                    || self
                        .bfs_exhausted
                        .iter()
                        .any(|&c| self.bfs_comps[c as usize].contains_least)
                {
                    self.flood_network(world, handle);
                } else {
                    debug_assert!(
                        net.named_min_stamp != self.changes || net.named_min > net.least,
                        "lesser-ID naming piece must have forced a flood"
                    );
                    for i in 0..self.bfs_exhausted.len() {
                        let comp = self.bfs_exhausted[i] as usize;
                        let mut node = self.bfs_comps[comp].head_v;
                        while node != u32::MAX {
                            let entity = self.bfs_nodes[node as usize].entity;
                            node = self.bfs_nodes[node as usize].v_next;
                            let kept = self.unlink_piece(entity.slot());
                            self.found_piece(world, entity, Some(kept));
                        }
                    }
                    self.push_whole(handle);
                }
            }
        }
        for at in 0..self.changed.len() {
            let entity = self.changed[at];
            self.found_piece(world, entity, None);
        }
        let before_untouched = self.found.len();
        self.at.resize(world.slots(), u32::MAX);
        let mut singles = 0u64;
        for (at, found) in self.found.iter().enumerate() {
            if found.whole == u32::MAX {
                singles += 1;
                self.at[found.entity.slot()] = at as u32;
                let reach = f64::from(found.reach);
                if found.both && index.position(found.entity).is_some() && reach >= 0.0 {
                    self.most = self.most.max(reach);
                }
            }
        }
        self.flooded += singles;
        let out = self
            .changed
            .iter()
            .copied()
            .filter(|&entity| index.position(entity).is_none());
        self.outside.extend(out);
        self.outside.sort_unstable();
        self.outside.dedup();
        // The networks the pieces new or moved reach, or are reached by, join whole: their own
        // pieces still reach each other, and nothing else changed near them.
        let mut placed = true;
        let mut near = std::mem::take(&mut self.near);
        for a in 0..before_untouched {
            let found = self.found[a];
            if !found.both {
                continue;
            }
            self.near(index, &found, &mut near);
            for &other in &near {
                if self.index_of(other).is_some() {
                    continue;
                }
                let kept = self.pieces[other.slot()];
                debug_assert_eq!(
                    kept.entity, other,
                    "the index holds only pieces found or kept"
                );
                if kept.entity != other {
                    placed = false;
                    continue;
                }
                let network = self.networks[kept.network as usize];
                if kept.kind != found.kind || network.touched == self.changes {
                    continue;
                }
                self.touch(kept.network);
                self.push_whole(kept.network);
            }
        }
        self.near = near;
        self.found.sort_unstable_by_key(|found| found.id);
        for (at, found) in self.found.iter().enumerate() {
            match found.whole {
                u32::MAX => self.at[found.entity.slot()] = at as u32,
                whole => self.networks[whole as usize].found = at as u32,
            }
        }
        self.join(index) && placed
    }

    /// Unlinks the kept piece at `slot` from its network's doubly-linked list and subtracts its
    /// count and sums from that network.
    fn unlink_piece(&mut self, slot: usize) -> Kept {
        let kept = self.pieces[slot];
        debug_assert_ne!(kept.entity, Entity::DEAD);
        let net = &mut self.networks[kept.network as usize];
        if kept.prev != u32::MAX {
            self.pieces[kept.prev as usize].next = kept.next;
        } else {
            debug_assert_eq!(net.first, slot as u32);
            net.first = kept.next;
        }
        if kept.next != u32::MAX {
            self.pieces[kept.next as usize].prev = kept.prev;
        }
        net.pieces -= 1;
        for (sum, old) in net.sums.iter_mut().zip(kept.sums) {
            *sum -= old;
        }
        self.pieces[slot].entity = Entity::DEAD;
        self.pieces[slot].prev = u32::MAX;
        self.pieces[slot].next = u32::MAX;
        kept
    }

    /// Records `id` of a moved or new piece naming network `handle` in the current change.
    fn record_named(&mut self, handle: u32, id: EntityId) {
        let net = &mut self.networks[handle as usize];
        if id <= net.least {
            net.must_flood = self.changes;
        }
        if net.named_min_stamp != self.changes || id < net.named_min {
            net.named_min_stamp = self.changes;
            net.named_min = id;
        }
    }

    /// Pushes every surviving piece of network `handle` onto `self.found`.
    fn flood_network(&mut self, world: &World, handle: u32) {
        let mut slot = self.networks[handle as usize].first;
        while slot != u32::MAX {
            let kept = self.pieces[slot as usize];
            slot = kept.next;
            debug_assert_ne!(kept.entity, Entity::DEAD);
            self.found_piece(world, kept.entity, Some(kept));
        }
    }

    /// Pushes network `handle` onto `self.found` as a single whole entry.
    fn push_whole(&mut self, handle: u32) {
        let network = self.networks[handle as usize];
        self.found.push(Found {
            id: network.least,
            entity: network.entity,
            at: DVec2::ZERO,
            reach: 0.0,
            kind: network.kind,
            sums: network.sums,
            was: Some(network.entity),
            pieces: network.pieces,
            whole: handle,
            first: network.first,
            both: false,
            made: u32::MAX,
        });
    }

    /// Finalizes a touched network proved still connected: recomputes `least` if it left, and
    /// floods if a moved or new piece naming it has `id <= least`, else pushes it whole.
    fn finish_connected(&mut self, world: &World, handle: u32, lost_least: bool) {
        if lost_least {
            let mut slot = self.networks[handle as usize].first;
            debug_assert_ne!(slot, u32::MAX, "a connected network has surviving pieces");
            let mut least = self.pieces[slot as usize].id;
            slot = self.pieces[slot as usize].next;
            while slot != u32::MAX {
                let kept = self.pieces[slot as usize];
                if kept.id < least {
                    least = kept.id;
                }
                slot = kept.next;
            }
            self.networks[handle as usize].least = least;
        }
        let net = self.networks[handle as usize];
        if net.named_min_stamp == self.changes && net.named_min <= net.least {
            self.flood_network(world, handle);
        } else {
            self.push_whole(handle);
        }
    }

    /// Seeds `bfs_nodes` and `bfs_comps` with the deduplicated surviving old neighbors in
    /// `handle` of `self.leaving[start..end]`, stopping early past `MAX_LOCAL_FRONTIERS`.
    fn collect_seeds(
        &mut self,
        index: &crate::ChunkIndex<P>,
        handle: u32,
        start: usize,
        end: usize,
    ) {
        self.bfs_nodes.clear();
        self.bfs_comps.clear();
        let least = self.networks[handle as usize].least;
        for li in start..end {
            let leaving = self.leaving[li];
            let reach = f64::from(leaving.reach);
            if reach >= 0.0 {
                for other in index.in_radius(leaving.at, reach) {
                    if self.seed_bfs(other, handle, least)
                        && self.bfs_comps.len() > MAX_LOCAL_FRONTIERS
                    {
                        return;
                    }
                }
            }
            if crate::chunk_index::chunk_key(leaving.at.x, leaving.at.y).is_some() {
                for other in index.in_radius(leaving.at, self.most) {
                    let kept = self.pieces[other.slot()];
                    if kept.entity != other || kept.network != handle {
                        continue;
                    }
                    let q_reach = f64::from(f32::from_bits(kept.reach));
                    let corners = (kept.at - q_reach).cmple(kept.at + q_reach).all();
                    if q_reach >= 0.0
                        && corners
                        && leaving.at.distance_squared(kept.at) <= q_reach * q_reach
                        && self.seed_bfs(other, handle, least)
                        && self.bfs_comps.len() > MAX_LOCAL_FRONTIERS
                    {
                        return;
                    }
                }
                for oi in 0..self.outside.len() {
                    let other = self.outside[oi];
                    let kept = self.pieces[other.slot()];
                    if kept.entity != other || kept.network != handle {
                        continue;
                    }
                    let q_reach = f64::from(f32::from_bits(kept.reach));
                    let corners = (kept.at - q_reach).cmple(kept.at + q_reach).all();
                    if q_reach >= 0.0
                        && corners
                        && leaving.at.distance_squared(kept.at) <= q_reach * q_reach
                        && self.seed_bfs(other, handle, least)
                        && self.bfs_comps.len() > MAX_LOCAL_FRONTIERS
                    {
                        return;
                    }
                }
            }
        }
    }

    /// Adds surviving piece `entity` of `handle` as a new BFS seed if not already seeded.
    fn seed_bfs(&mut self, entity: Entity, handle: u32, least: EntityId) -> bool {
        let slot = entity.slot();
        let kept = self.pieces[slot];
        if kept.entity != entity || kept.network != handle || self.bfs_owner[slot] != u32::MAX {
            return false;
        }
        let node = self.bfs_nodes.len() as u32;
        let comp = self.bfs_comps.len() as u32;
        self.bfs_owner[slot] = comp;
        self.bfs_nodes.push(BfsNode {
            entity,
            q_next: u32::MAX,
            v_next: u32::MAX,
        });
        self.bfs_comps.push(BfsComp {
            parent: comp,
            active: true,
            contains_least: kept.id == least,
            head_q: node,
            tail_q: node,
            head_v: node,
            tail_v: node,
        });
        true
    }

    /// Runs lockstep multi-source BFS across `self.bfs_comps` within `handle`, stopping as soon as
    /// at most one frontier component remains active.
    fn run_local_bfs(&mut self, index: &crate::ChunkIndex<P>, handle: u32) {
        let k = self.bfs_comps.len();
        let least = self.networks[handle as usize].least;
        let mut active_count = k;
        self.bfs_exhausted.clear();
        while active_count > 1 {
            for c in 0..k {
                if active_count <= 1 {
                    break;
                }
                if !self.bfs_comps[c].active {
                    continue;
                }
                debug_assert_eq!(self.bfs_comps[c].parent, c as u32);
                let head = self.bfs_comps[c].head_q;
                if head == u32::MAX {
                    self.bfs_comps[c].active = false;
                    active_count -= 1;
                    self.bfs_exhausted.push(c as u32);
                    continue;
                }
                let next = self.bfs_nodes[head as usize].q_next;
                self.bfs_comps[c].head_q = next;
                if next == u32::MAX {
                    self.bfs_comps[c].tail_q = u32::MAX;
                }
                let u = self.bfs_nodes[head as usize].entity;
                let u_kept = self.pieces[u.slot()];
                let u_at = u_kept.at;
                let u_reach = f64::from(f32::from_bits(u_kept.reach));
                let rc = c as u32;
                if u_reach >= 0.0 {
                    for other in index.in_radius(u_at, u_reach) {
                        self.bfs_visit(other, handle, least, rc, &mut active_count);
                        if active_count <= 1 {
                            break;
                        }
                    }
                }
                if active_count > 1 && index.position(u).is_some() {
                    for other in index.in_radius(u_at, self.most) {
                        let kept = self.pieces[other.slot()];
                        if kept.entity != other || kept.network != handle {
                            continue;
                        }
                        let q_reach = f64::from(f32::from_bits(kept.reach));
                        let corners = (kept.at - q_reach).cmple(kept.at + q_reach).all();
                        if q_reach >= 0.0
                            && corners
                            && u_at.distance_squared(kept.at) <= q_reach * q_reach
                        {
                            self.bfs_visit(other, handle, least, rc, &mut active_count);
                            if active_count <= 1 {
                                break;
                            }
                        }
                    }
                }
                if active_count > 1 && index.position(u).is_some() {
                    for oi in 0..self.outside.len() {
                        let other = self.outside[oi];
                        let kept = self.pieces[other.slot()];
                        if kept.entity != other || kept.network != handle {
                            continue;
                        }
                        let q_reach = f64::from(f32::from_bits(kept.reach));
                        let corners = (kept.at - q_reach).cmple(kept.at + q_reach).all();
                        if q_reach >= 0.0
                            && corners
                            && u_at.distance_squared(kept.at) <= q_reach * q_reach
                        {
                            self.bfs_visit(other, handle, least, rc, &mut active_count);
                            if active_count <= 1 {
                                break;
                            }
                        }
                    }
                }
                if active_count > 1 && self.bfs_comps[c].head_q == u32::MAX {
                    self.bfs_comps[c].active = false;
                    active_count -= 1;
                    self.bfs_exhausted.push(rc);
                }
            }
        }
    }

    /// Visits candidate neighbor `other` from active root component `rc` during a local BFS.
    fn bfs_visit(
        &mut self,
        other: Entity,
        handle: u32,
        least: EntityId,
        rc: u32,
        active_count: &mut usize,
    ) {
        let slot = other.slot();
        let kept = self.pieces[slot];
        if kept.entity != other || kept.network != handle {
            return;
        }
        let owner = self.bfs_owner[slot];
        if owner == u32::MAX {
            let node = self.bfs_nodes.len() as u32;
            self.bfs_owner[slot] = rc;
            self.bfs_nodes.push(BfsNode {
                entity: other,
                q_next: u32::MAX,
                v_next: u32::MAX,
            });
            let comp = &mut self.bfs_comps[rc as usize];
            if kept.id == least {
                comp.contains_least = true;
            }
            if comp.head_q == u32::MAX {
                comp.head_q = node;
                comp.tail_q = node;
            } else {
                self.bfs_nodes[comp.tail_q as usize].q_next = node;
                comp.tail_q = node;
            }
            self.bfs_nodes[comp.tail_v as usize].v_next = node;
            comp.tail_v = node;
            return;
        }
        let ro = bfs_find(&mut self.bfs_comps, owner);
        if ro == rc {
            return;
        }
        let ro_comp = self.bfs_comps[ro as usize];
        debug_assert!(ro_comp.active, "an exhausted component is isolated");
        self.bfs_comps[ro as usize].parent = rc;
        if ro_comp.active {
            self.bfs_comps[ro as usize].active = false;
            *active_count -= 1;
        }
        let rc_comp = &mut self.bfs_comps[rc as usize];
        rc_comp.contains_least |= ro_comp.contains_least;
        if ro_comp.head_q != u32::MAX {
            if rc_comp.head_q == u32::MAX {
                rc_comp.head_q = ro_comp.head_q;
                rc_comp.tail_q = ro_comp.tail_q;
            } else {
                self.bfs_nodes[rc_comp.tail_q as usize].q_next = ro_comp.head_q;
                rc_comp.tail_q = ro_comp.tail_q;
            }
        }
        if ro_comp.head_v != u32::MAX {
            self.bfs_nodes[rc_comp.tail_v as usize].v_next = ro_comp.head_v;
            rc_comp.tail_v = ro_comp.tail_v;
        }
    }

    /// Resets `bfs_owner` only for slots visited in `bfs_nodes`.
    fn clear_bfs_owner(&mut self) {
        for node in &self.bfs_nodes {
            self.bfs_owner[node.entity.slot()] = u32::MAX;
        }
    }

    /// Puts network `handle` among those the current change touched, once.
    fn touch(&mut self, handle: u32) {
        let network = &mut self.networks[handle as usize];
        if network.touched != self.changes {
            network.touched = self.changes;
            network.found = u32::MAX;
            self.touched.push(handle);
        }
    }

    /// Finds piece `entity` for a change: new, or `kept` as last looked at.
    fn found_piece(&mut self, world: &World, entity: Entity, kept: Option<Kept>) {
        let got = world.get::<P>(entity).expect("a piece");
        let at = world.get::<Transform>(entity).expect("a piece");
        let at = at.translation.truncate();
        let both = kept.is_none_or(|kept| {
            kept.at != at || kept.reach != got.reach().to_bits() || kept.kind != got.kind()
        });
        self.found.push(Found::piece(world, entity, got, at, both));
    }

    /// Network entity `entity`'s handle, if it's one of ours.
    fn handle(&self, entity: Entity) -> Option<u32> {
        let handle = *self.handles.get(entity.slot())?;
        let network = self.networks.get(handle as usize)?;
        (network.entity == entity).then_some(handle)
    }

    /// Piece `entity`'s index in `found`, if found.
    fn index_of(&self, entity: Entity) -> Option<u32> {
        let at = *self.at.get(entity.slot())?;
        let found = self.found.get(at as usize)?;
        (found.entity == entity && found.whole == u32::MAX).then_some(at)
    }

    /// Network entity `entity`'s index in `olds`, if there.
    fn old_index(&self, entity: Entity) -> Option<usize> {
        let at = *self.old_at.get(entity.slot())? as usize;
        let old = self.olds.get(at)?;
        (old.entity == entity).then_some(at)
    }

    /// Sets `near` to the pieces that found piece `a` reaches, then those that reach it.
    fn near(&self, index: &crate::ChunkIndex<P>, a: &Found, near: &mut Vec<Entity>) {
        near.clear();
        let reach = f64::from(a.reach);
        if reach >= 0.0 {
            near.extend(index.in_radius(a.at, reach));
        }
        self.reaching(index, a, near);
    }

    /// Pushes onto `near` the pieces that reach found piece `a`: those whose own look, as a
    /// rebuild's, finds it. They are within `most` of it. The index returns those it holds, and
    /// `outside` holds the rest.
    fn reaching(&self, index: &crate::ChunkIndex<P>, a: &Found, near: &mut Vec<Entity>) {
        // A look finds only pieces the index holds.
        if index.position(a.entity).is_none() {
            return;
        }
        for other in index.in_radius(a.at, self.most) {
            let reach = match self.index_of(other) {
                Some(b) => self.found[b as usize].reach,
                None => f32::from_bits(self.pieces[other.slot()].reach),
            };
            let (reach, at) = (f64::from(reach), index.position(other).expect("held"));
            // As `in_radius` measures, from the piece found to the middle of the look.
            if reach >= 0.0 && a.at.distance_squared(at) <= reach * reach {
                near.push(other);
            }
        }
        for &other in &self.outside {
            let (reach, at) = match self.index_of(other) {
                Some(b) => (self.found[b as usize].reach, self.found[b as usize].at),
                None => {
                    let kept = &self.pieces[other.slot()];
                    (f32::from_bits(kept.reach), kept.at)
                }
            };
            let reach = f64::from(reach);
            // As `in_radius` looks: a NaN corner, as infinity less infinity, overlaps nothing.
            let corners = (at - reach).cmple(at + reach).all();
            if reach >= 0.0 && corners && a.at.distance_squared(at) <= reach * reach {
                near.push(other);
            }
        }
    }

    /// Joins the found pieces that reach each other, and the networks found whole they reach, into
    /// sets: each found's `parents` entry is its set's root, the set's least ID. Then lists each
    /// set's members by ID.
    ///
    /// Returns false if a found piece reached a piece it couldn't place, as
    /// [`union_with`](Self::union_with) says, and skips that piece.
    fn join(&mut self, index: &crate::ChunkIndex<P>) -> bool {
        let count = self.found.len() as u32;
        self.parents.clear();
        self.parents.extend(0..count);
        let mut placed = true;
        let mut near = std::mem::take(&mut self.near);
        for a in 0..count {
            let found = self.found[a as usize];
            if found.whole != u32::MAX {
                continue;
            }
            let reach = f64::from(found.reach);
            if reach >= 0.0 {
                for other in index.in_radius(found.at, reach) {
                    placed &= self.union_with(a, other);
                }
            }
            if found.both {
                near.clear();
                self.reaching(index, &found, &mut near);
                for &other in &near {
                    placed &= self.union_with(a, other);
                }
            }
        }
        self.near = near;
        for a in 0..count {
            let root = find(&mut self.parents, a);
            self.parents[a as usize] = root;
        }
        // Each set's members, by ID, after the sets before it: a count of each root's, summed.
        self.starts.clear();
        self.starts.resize(count as usize + 1, 0);
        for &root in &self.parents {
            self.starts[root as usize + 1] += 1;
        }
        for at in 1..self.starts.len() {
            self.starts[at] += self.starts[at - 1];
        }
        self.members.clear();
        self.members.resize(count as usize, 0);
        for (a, &root) in self.parents.iter().enumerate() {
            let next = &mut self.starts[root as usize];
            self.members[*next as usize] = a as u32;
            *next += 1;
        }
        // Each set's start moved to the next's: move them back.
        self.starts.copy_within(..count as usize, 1);
        self.starts[0] = 0;
        placed
    }

    /// Joins found `a`'s set with piece `other`'s, if they're of one kind.
    ///
    /// Returns false, joining nothing, if `other` is neither found nor kept, or of `a`'s kind in a
    /// network the change didn't reach. Only a wrong index or lost tracking leaves either.
    fn union_with(&mut self, a: u32, other: Entity) -> bool {
        let b = match self.index_of(other) {
            Some(b) => b,
            // A piece of a network found whole, or of a network of another kind.
            None => {
                let kept = self.pieces[other.slot()];
                debug_assert_eq!(
                    kept.entity, other,
                    "the index holds only pieces found or kept"
                );
                if kept.entity != other {
                    return false;
                }
                let network = &self.networks[kept.network as usize];
                if network.touched != self.changes || network.found == u32::MAX {
                    let kind = self.found[a as usize].kind;
                    debug_assert_ne!(network.kind, kind, "a network out of a change's reach");
                    return network.kind != kind;
                }
                network.found
            }
        };
        if self.found[b as usize].kind == self.found[a as usize].kind {
            union(&mut self.parents, a, b);
        }
        true
    }

    /// Makes the networks of the sets found: which entity holds each, its pieces' sums, and what it
    /// carries over from the networks before. A rebuild makes every network; a change only those
    /// it touched.
    fn make(&mut self, world: &mut World, whole: bool) {
        let _zone = gg_core::zone!("make networks");
        if whole {
            self.rebuilt += 1;
            self.networks.clear();
            self.free.clear();
        }
        // The networks before, by where their pieces first name them, and what each held.
        self.olds.clear();
        self.old_at.resize(world.slots(), u32::MAX);
        for at in 0..self.found.len() {
            let found = self.found[at];
            let Some(was) = found.was else { continue };
            let old = match self.old_index(was) {
                Some(old) => old,
                None => {
                    let network = world.get::<P::Network>(was).expect("found there");
                    self.old_at[was.slot()] = self.olds.len() as u32;
                    self.olds.push(Old {
                        entity: was,
                        handle: self.handle(was).unwrap_or(u32::MAX),
                        held: P::held(network),
                        capacity: 0,
                        part: 0,
                        given: 0,
                        first: at as u32,
                        taken: false,
                    });
                    self.olds.len() - 1
                }
            };
            self.olds[old].capacity += found.sums[0];
        }
        self.made.clear();
        self.carried.clear();
        for root in 0..self.found.len() {
            if self.parents[root] != root as u32 {
                continue;
            }
            let range = self.starts[root] as usize..self.starts[root + 1] as usize;
            let (mut sums, mut pieces, mut taken) = ([0u64; 3], 0, None);
            let (mut kept_whole, mut list) = (u32::MAX, u32::MAX);
            for &b in &self.members[range.clone()] {
                let found = &self.found[b as usize];
                for (sum, add) in sums.iter_mut().zip(found.sums) {
                    *sum += add;
                }
                pieces += found.pieces;
                if let Some(was) = found.was {
                    let old = &mut self.olds[self.old_at[was.slot()] as usize];
                    old.part += found.sums[0];
                    // The first network before, by its members' IDs, that no network took yet.
                    if taken.is_none() && !old.taken {
                        old.taken = true;
                        taken = Some(*old);
                        if found.whole != u32::MAX {
                            debug_assert_eq!(old.handle, found.whole);
                            kept_whole = found.whole;
                            list = found.first;
                        }
                    }
                }
            }
            // A network joined whole that keeps its entity keeps its pieces' list.
            let (entity, handle) = match taken {
                Some(old) => (old.entity, old.handle),
                None => (world.spawn(P::Network::default()), u32::MAX),
            };
            let mut network = Network {
                entity,
                kind: self.found[root].kind,
                pieces,
                sums,
                least: self.found[root].id,
                first: u32::MAX,
                touched: self.changes,
                found: u32::MAX,
                must_flood: 0,
                named_min_stamp: 0,
                named_min: self.found[root].id,
            };
            let handle = match handle {
                u32::MAX => self.free.pop().unwrap_or_else(|| {
                    self.networks.push(network);
                    self.networks.len() as u32 - 1
                }),
                handle => handle,
            };
            let made = self.made.len() as u32;
            self.made.push(handle);
            let mut carried = 0u64;
            for at in range {
                let b = self.members[at] as usize;
                self.found[b].made = made;
                let found = self.found[b];
                if let Some(was) = found.was {
                    let old = &mut self.olds[self.old_at[was.slot()] as usize];
                    carried = carried.saturating_add(old.take_share());
                }
                if found.whole == u32::MAX {
                    let slot = found.entity.slot();
                    if list != u32::MAX {
                        debug_assert_eq!(self.pieces[list as usize].prev, u32::MAX);
                        self.pieces[list as usize].prev = slot as u32;
                    }
                    self.pieces[slot] = Kept {
                        entity: found.entity,
                        id: found.id,
                        at: found.at,
                        reach: found.reach.to_bits(),
                        kind: found.kind,
                        sums: found.sums,
                        network: handle,
                        prev: u32::MAX,
                        next: list,
                    };
                    list = slot as u32;
                    if found.was != Some(entity) {
                        let got = world.get_mut::<P>(found.entity).expect("found");
                        got.set_network(Some(entity));
                    }
                } else if found.whole != kept_whole {
                    // A network joined whole to another, or whose old entity was taken by a
                    // lesser-ID component: walk its snapshotted list and rename its pieces.
                    let mut slot = found.first;
                    while slot != u32::MAX {
                        let next = self.pieces[slot as usize].next;
                        if list != u32::MAX {
                            debug_assert_eq!(self.pieces[list as usize].prev, u32::MAX);
                            self.pieces[list as usize].prev = slot;
                        }
                        let kept = &mut self.pieces[slot as usize];
                        kept.prev = u32::MAX;
                        kept.next = list;
                        kept.network = handle;
                        let piece_entity = kept.entity;
                        list = slot;
                        let got = world.get_mut::<P>(piece_entity).expect("kept");
                        got.set_network(Some(entity));
                        slot = next;
                    }
                }
            }
            self.carried.push(carried);
            network.first = list;
            self.networks[handle as usize] = network;
            if self.handles.len() <= entity.slot() {
                self.handles.resize(world.slots(), u32::MAX);
            }
            self.handles[entity.slot()] = handle;
        }
        // A simultaneous join can give another part the old network's entity.
        // The remainder still follows the least ID among that network's surviving pieces.
        for old in &self.olds {
            let rest = old.held.saturating_sub(old.given);
            let made = self.found[old.first as usize].made;
            let carried = &mut self.carried[made as usize];
            *carried = carried.saturating_add(rest);
        }
        for (&handle, &carried) in self.made.iter().zip(&self.carried) {
            let network = self.networks[handle as usize];
            let got = world.get::<P::Network>(network.entity).expect("made");
            let mut set = got.clone();
            let sums = [network.sums[0], 0, 0];
            P::solve(&mut set, network.kind, network.pieces, sums, Some(carried));
            if set != *got {
                *world.get_mut::<P::Network>(network.entity).expect("made") = set;
            }
        }
        // Every other entity with a network component goes, by ID, whatever the networks before
        // were: after a rebuild, any; after a change, those it touched. So a world rebuilding
        // afresh, as a copy does, ends as one kept by changes.
        self.gone.clear();
        if whole {
            self.ours.clear();
            self.ours.resize(world.slots(), Entity::DEAD);
            for network in &self.networks {
                self.ours[network.entity.slot()] = network.entity;
            }
            for (entity, _) in world.query::<(Entity, &P::Network)>() {
                if self.ours[entity.slot()] != entity {
                    self.gone.push((world.id(entity).expect("alive"), entity));
                }
            }
        } else {
            for at in 0..self.touched.len() {
                let handle = self.touched[at];
                let entity = self.networks[handle as usize].entity;
                if self
                    .old_index(entity)
                    .is_some_and(|old| self.olds[old].taken)
                {
                    continue;
                }
                self.gone.push((world.id(entity).expect("alive"), entity));
                self.networks[handle as usize].entity = Entity::DEAD;
                self.free.push(handle);
            }
        }
        self.gone.sort_unstable_by_key(|&(id, _)| id);
        cleanup_unkept::<P>(
            world,
            &self.gone,
            &mut self.ours,
            &mut self.remove_only,
            &mut self.despawning,
            &mut self.unparent,
        );
    }

    /// Solves each network's tick, setting its entity's component where it changes.
    fn solve(&self, world: &mut World) {
        for network in &self.networks {
            let Some(got) = world.get::<P::Network>(network.entity) else {
                continue;
            };
            let mut set = got.clone();
            P::solve(&mut set, network.kind, network.pieces, network.sums, None);
            if set != *got {
                *world.get_mut::<P::Network>(network.entity).expect("there") = set;
            }
        }
    }
}

/// The root of `c`'s BFS component, halving the path to it.
fn bfs_find(comps: &mut [BfsComp], mut c: u32) -> u32 {
    while comps[c as usize].parent != c {
        let up = comps[comps[c as usize].parent as usize].parent;
        comps[c as usize].parent = up;
        c = up;
    }
    c
}

/// The root of `a`'s set, halving the path to it.
fn find(parents: &mut [u32], mut a: u32) -> u32 {
    while parents[a as usize] != a {
        let up = parents[parents[a as usize] as usize];
        parents[a as usize] = up;
        a = up;
    }
    a
}

/// Joins `a`'s and `b`'s sets, under the lesser root.
fn union(parents: &mut [u32], a: u32, b: u32) {
    let (a, b) = (find(parents, a), find(parents, b));
    let (low, high) = (a.min(b), a.max(b));
    parents[high as usize] = low;
}

#[cfg(test)]
mod tests;
