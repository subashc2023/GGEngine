//! Pipes and power as networks: pieces that reach each other form a network, which a tick solves
//! as a whole, so a tick costs the networks, not the pieces.
//!
//! A network is rebuilt only as a piece joins, leaves, moves or changes what it connects to.
//! Between, the pieces' flows are summed per network and kept up to date from the pieces that
//! changed. Each network's state is a component on an entity of its own, which the step makes and
//! despawns, so the hash, snapshots, peers and scenes carry it like any other.

use std::marker::PhantomData;

use gg_core::math::DVec2;

use crate::ecs::{ComponentId, Writable};
use crate::{Component, Entity, EntityId, Parent, Reflect, Transform, World};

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
/// - **Rebuilding.** A network that splits shares its fluid among the parts in proportion to their
///   capacities, rounded down, the rest going to the part with its least ID. Networks that join pool
///   theirs. A pipe taken away leaves its fluid to the pipes left, and fluid past their capacity is
///   lost.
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
    /// Units of fluid it holds. A change by code or a tool pours fluid in or out.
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

    fn reach(&self) -> f32;

    /// What a piece connects by besides its place and reach: pieces of other kinds don't connect.
    fn kind(&self) -> u32;

    fn network(&self) -> Option<Entity>;

    fn set_network(&mut self, network: Option<Entity>);

    /// What its network sums of it: its capacity, what it puts in and what it takes out.
    fn sums(&self) -> [u64; 3];

    /// The state its network carries over a rebuild, such as fluid held.
    fn held(network: &Self::Network) -> u64;

    /// Sets `network` from its pieces' `kind`, `count` and `sums`, and `held` carried over a
    /// rebuild, if given, and solves a tick if `tick`.
    fn solve(network: &mut Self::Network, kind: u32, count: u32, sums: [u64; 3], held: Option<u64>);
}

impl Piece for Pipe {
    type Network = PipeNetwork;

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
        let mut contents = held.map_or(network.contents, |held| held.min(capacity));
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

/// Steps every network of [`Pipe`]s and of [`Power`] once: rebuilds those whose pieces joined, left,
/// moved or changed what they connect to, then solves each network's tick.
///
/// A tick costs the networks, and the pieces that changed since the last. A rebuild costs every
/// piece of the kind, and finds which reach which through their [`ChunkIndex`](crate::ChunkIndex).
/// Networks go in order of their pieces' least ID, and their entities spawn in that order, so every
/// run and peer steps alike. The world keeps what it knows as resources whose copies are empty: a
/// restored world looks at every piece once, and finds the networks its pieces name.
pub fn step_networks(world: &mut World) {
    let _zone = gg_core::zone!();
    step::<Pipe>(world);
    step::<Power>(world);
}

fn step<P: Piece>(world: &mut World) {
    if world.component::<P>().is_none() {
        return;
    }
    if world.resource::<Networks<P>>().is_none() {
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

/// What [`step_networks`] knows of a world's networks of one kind of piece, and a rebuild's scratch,
/// kept for its memory.
struct Networks<P> {
    /// The serial of the world looked at, and its change tick when last looked.
    seen: Option<(u64, u64)>,
    /// Each slot's piece, by slot.
    pieces: Vec<Kept>,
    /// The networks, by their pieces' least ID.
    networks: Vec<Network>,
    /// A rebuild's networks by their entities' slots, and the entities with a network component
    /// that no network holds, by ID.
    ours: Vec<Entity>,
    gone: Vec<(EntityId, Entity)>,
    /// How many pieces the last rebuild found. Between rebuilds, the pieces are those it found
    /// while their count stays and every piece that joined a table since is one of them, as a piece
    /// does that moves between tables when it sleeps or wakes.
    count: usize,
    /// Rebuilds so far, for tests.
    rebuilt: u64,
    /// A rebuild's pieces, by ID.
    found: Vec<Found>,
    /// A rebuild's sets: each found piece's parent, by index in `found`.
    parents: Vec<u32>,
    /// A rebuild's index in `found` of each slot's piece, or `u32::MAX`.
    at: Vec<u32>,
    /// A rebuild's found pieces, by set, each set's by ID, and where each set starts in it.
    members: Vec<u32>,
    starts: Vec<u32>,
    /// A rebuild's networks as they were, and the index of each slot's among them, or `u32::MAX`.
    olds: Vec<Old>,
    old_at: Vec<u32>,
    /// What each network carries over a rebuild.
    carried: Vec<u64>,
    kind: PhantomData<fn() -> P>,
}

/// A piece as last looked at.
#[derive(Clone, Copy)]
struct Kept {
    entity: Entity,
    at: DVec2,
    reach: u32,
    kind: u32,
    sums: [u64; 3],
    /// Its network's index.
    network: u32,
}

impl Kept {
    const NONE: Self = Self {
        entity: Entity::DEAD,
        at: DVec2::ZERO,
        reach: 0,
        kind: 0,
        sums: [0; 3],
        network: u32::MAX,
    };
}

/// A network: its entity, and its pieces' count and sums.
#[derive(Clone, Copy)]
struct Network {
    entity: Entity,
    kind: u32,
    pieces: u32,
    sums: [u64; 3],
}

/// A piece found by a rebuild.
#[derive(Clone, Copy)]
struct Found {
    id: EntityId,
    entity: Entity,
    at: DVec2,
    reach: f32,
    kind: u32,
    sums: [u64; 3],
    /// The network its piece names, as it was, if that's there.
    was: Option<Entity>,
}

/// A network as it was before a rebuild.
#[derive(Clone, Copy)]
struct Old {
    /// What it held, and its pieces' capacities now.
    held: u64,
    capacity: u64,
    /// What it gave the networks now, and the first of them, its least ID's.
    given: u64,
    first: u32,
    /// Whether a network now holds its entity.
    taken: bool,
}

impl<P> Default for Networks<P> {
    fn default() -> Self {
        Self {
            seen: None,
            pieces: Vec::new(),
            networks: Vec::new(),
            ours: Vec::new(),
            gone: Vec::new(),
            count: 0,
            rebuilt: 0,
            found: Vec::new(),
            parents: Vec::new(),
            at: Vec::new(),
            members: Vec::new(),
            starts: Vec::new(),
            olds: Vec::new(),
            old_at: Vec::new(),
            carried: Vec::new(),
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
    }
}

impl<P: Piece> Networks<P> {
    /// Brings the networks up to date with `world`'s pieces, rebuilding them if their pieces joined,
    /// left, moved or changed what they connect to. Returns whether it looked at a change.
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
        self.pieces.resize(world.slots(), Kept::NONE);
        let mut count = 0;
        for rows in world.tables() {
            if !(rows.has(piece) && rows.has(transform) && !parent.is_some_and(|p| rows.has(p))) {
                continue;
            }
            count += rows.entities().len();
            let Some(since) = since.filter(|_| !rebuild) else {
                continue;
            };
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
            let entities = rows.entities();
            for row in crate::ecs::marked_since(&marks, entities.len(), since) {
                let (entity, got, at) = (entities[row], &pieces[row], &transforms[row]);
                // A piece that joined this table is one the last rebuild found, moved here, or
                // new, which rebuilds.
                let kept = self.pieces[entity.slot()];
                let network = self.networks.get(kept.network as usize);
                let same = kept.entity == entity
                    && kept.at == at.translation.truncate()
                    && kept.reach == got.reach().to_bits()
                    && kept.kind == got.kind()
                    && network.is_some_and(|network| got.network() == Some(network.entity));
                if !same {
                    rebuild = true;
                    break;
                }
                // Sums only change, so a network's are its pieces' whatever the order.
                let network = &mut self.networks[kept.network as usize];
                let sums = got.sums();
                for (sum, (new, old)) in network.sums.iter_mut().zip(sums.iter().zip(kept.sums)) {
                    *sum = *sum - old + new;
                }
                self.pieces[entity.slot()].sums = sums;
            }
        }
        // Every piece now is one found, so the same count is the same pieces. Fewer or more is a
        // piece gone or new.
        if count != self.count {
            (rebuild, looked) = (true, true);
        }
        // A network's entity despawned, its component taken away, or another entity given one,
        // rebuilds them.
        if !rebuild {
            let gone = |network: &Network| world.get::<P::Network>(network.entity).is_none();
            let held = world.component::<P::Network>().map_or(0, |id| {
                let tables = world.tables().iter().filter(|rows| rows.has(id));
                tables.map(|rows| rows.entities().len()).sum()
            });
            rebuild = held != self.networks.len() || self.networks.iter().any(gone);
        }
        if rebuild {
            looked = true;
            self.find(world, piece, transform, parent);
            self.rebuild(world);
        }
        if looked {
            self.seen = Some((world.serial(), now));
        }
        looked
    }

    /// Finds every piece, by ID, and joins those that reach each other into sets: each found piece's
    /// `parents` entry is its set's root, the set's least ID.
    fn find(
        &mut self,
        world: &World,
        piece: ComponentId,
        transform: ComponentId,
        parent: Option<ComponentId>,
    ) {
        self.found.clear();
        for rows in world.tables() {
            if !(rows.has(piece) && rows.has(transform) && !parent.is_some_and(|p| rows.has(p))) {
                continue;
            }
            let pieces = rows.column::<P>(piece).expect("it has pieces");
            let transforms = rows
                .column::<Transform>(transform)
                .expect("it has transforms");
            let rows = rows.entities().iter().zip(pieces.iter().zip(transforms));
            for (&entity, (got, at)) in rows {
                let was = got.network();
                self.found.push(Found {
                    id: world.id(entity).expect("a row's entity is alive"),
                    entity,
                    at: at.translation.truncate(),
                    reach: got.reach(),
                    kind: got.kind(),
                    sums: got.sums(),
                    was: was.filter(|&was| world.get::<P::Network>(was).is_some()),
                });
            }
        }
        self.found.sort_unstable_by_key(|found| found.id);
        self.count = self.found.len();
        // Only the pieces found are kept, so a piece gone since can't pass for one found.
        self.pieces.fill(Kept::NONE);
        self.at.clear();
        self.at.resize(world.slots(), u32::MAX);
        for (index, found) in self.found.iter().enumerate() {
            self.at[found.entity.slot()] = index as u32;
        }
        let count = self.found.len() as u32;
        self.parents.clear();
        self.parents.extend(0..count);
        let index = world.resource::<crate::ChunkIndex<P>>();
        let index = index.expect("brought up to date");
        for (a, found) in self.found.iter().enumerate() {
            let reach = f64::from(found.reach);
            if reach.is_nan() || reach < 0.0 {
                continue;
            }
            for other in index.in_radius(found.at, reach) {
                let b = self.at[other.slot()];
                if b != u32::MAX && self.found[b as usize].kind == found.kind {
                    union(&mut self.parents, a as u32, b);
                }
            }
        }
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
    }

    /// Makes the networks of the sets `find` found: which entity holds each, its pieces' sums, and
    /// what it carries over from the networks before.
    fn rebuild(&mut self, world: &mut World) {
        let _zone = gg_core::zone!("rebuild networks");
        self.rebuilt += 1;
        // The networks before, by where their pieces first name them, and what each held.
        self.olds.clear();
        self.old_at.clear();
        self.old_at.resize(world.slots(), u32::MAX);
        for found in &self.found {
            let Some(was) = found.was else { continue };
            let at = &mut self.old_at[was.slot()];
            if *at == u32::MAX {
                *at = self.olds.len() as u32;
                let network = world.get::<P::Network>(was).expect("found there");
                self.olds.push(Old {
                    held: P::held(network),
                    capacity: 0,
                    given: 0,
                    first: u32::MAX,
                    taken: false,
                });
            }
            self.olds[*at as usize].capacity += found.sums[0];
        }
        self.networks.clear();
        for root in 0..self.found.len() {
            if self.parents[root] != root as u32 {
                continue;
            }
            let range = self.starts[root] as usize..self.starts[root + 1] as usize;
            let mut sums = [0u64; 3];
            let mut entity = None;
            for &b in &self.members[range.clone()] {
                let found = &self.found[b as usize];
                for (sum, add) in sums.iter_mut().zip(found.sums) {
                    *sum += add;
                }
                // The first network before, by its members' IDs, that no network took yet.
                if entity.is_none()
                    && let Some(was) = found.was
                {
                    let old = &mut self.olds[self.old_at[was.slot()] as usize];
                    if !old.taken {
                        old.taken = true;
                        entity = Some(was);
                    }
                }
            }
            let entity = entity.unwrap_or_else(|| world.spawn(P::Network::default()));
            let index = self.networks.len() as u32;
            self.networks.push(Network {
                entity,
                kind: self.found[root].kind,
                pieces: range.len() as u32,
                sums,
            });
            for &b in &self.members[range] {
                let found = self.found[b as usize];
                self.pieces[found.entity.slot()] = Kept {
                    entity: found.entity,
                    at: found.at,
                    reach: found.reach.to_bits(),
                    kind: found.kind,
                    sums: found.sums,
                    network: index,
                };
                if found.was != Some(entity) {
                    let got = world.get_mut::<P>(found.entity).expect("found");
                    got.set_network(Some(entity));
                }
            }
        }
        // What each network before held, shared among the networks its pieces are in now by their
        // capacities, rounded down, the rest to the network its least ID is in.
        self.carried.clear();
        self.carried.resize(self.networks.len(), 0);
        for found in &self.found {
            let Some(was) = found.was else { continue };
            let old = &mut self.olds[self.old_at[was.slot()] as usize];
            let network = self.pieces[found.entity.slot()].network;
            if old.first == u32::MAX {
                old.first = network;
            }
            let share = match old.capacity {
                0 => 0,
                capacity => {
                    let share = u128::from(old.held) * u128::from(found.sums[0]);
                    (share / u128::from(capacity)) as u64
                }
            };
            self.carried[network as usize] += share;
            old.given += share;
        }
        for old in &self.olds {
            self.carried[old.first as usize] += old.held - old.given;
        }
        for (network, &carried) in self.networks.iter().zip(&self.carried) {
            let got = world.get::<P::Network>(network.entity).expect("made");
            let mut set = got.clone();
            let sums = [network.sums[0], 0, 0];
            P::solve(&mut set, network.kind, network.pieces, sums, Some(carried));
            if set != *got {
                *world.get_mut::<P::Network>(network.entity).expect("made") = set;
            }
        }
        // Every other entity with a network component goes, by ID, whatever the networks before
        // were. So a world rebuilding afresh, as a copy does, ends as one rebuilding from its last
        // tick.
        self.ours.clear();
        self.ours.resize(world.slots(), Entity::DEAD);
        for network in &self.networks {
            self.ours[network.entity.slot()] = network.entity;
        }
        self.gone.clear();
        for (entity, _) in world.query::<(Entity, &P::Network)>() {
            if self.ours[entity.slot()] != entity {
                self.gone.push((world.id(entity).expect("alive"), entity));
            }
        }
        self.gone.sort_unstable_by_key(|&(id, _)| id);
        for &(_, entity) in &self.gone {
            world.despawn(entity).expect("alive");
        }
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
