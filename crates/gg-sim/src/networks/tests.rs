use super::*;
use crate::WorldSleep;
use gg_core::math::DVec3;

fn at(x: f32, y: f32) -> Transform {
    Transform::from_translation(DVec3::new(f64::from(x), f64::from(y), 0.0))
}

fn pipe(world: &mut World, x: f32, y: f32, flow: i32) -> Entity {
    let pipe = Pipe {
        flow,
        ..Pipe::default()
    };
    world.spawn((at(x, y), pipe))
}

fn network<P: Piece>(world: &World, piece: Entity) -> &P::Network {
    let network = world.get::<P>(piece).expect("a piece").network();
    world
        .get::<P::Network>(network.expect("in a network"))
        .expect("there")
}

fn count<N: Component>(world: &World) -> usize {
    world.query::<&N>().count()
}

#[test]
fn pipes_side_by_side_pool_their_fluid_and_pumps_fill_it_up_to_capacity() {
    let mut world = World::default();
    let pump = pipe(&mut world, 0.0, 0.0, 30);
    let pipes = [
        pump,
        pipe(&mut world, 1.0, 0.0, 0),
        pipe(&mut world, 2.0, 0.0, 0),
    ];
    // Corner to corner doesn't connect, nor does another fluid side by side.
    let corner = pipe(&mut world, 3.0, 1.0, 0);
    let oil = world.spawn((
        at(1.0, 1.0),
        Pipe {
            fluid: 1,
            ..Pipe::default()
        },
    ));
    step_networks(&mut world);
    assert_eq!(count::<PipeNetwork>(&world), 3);
    let first = world.get::<Pipe>(pump).expect("a pipe").network;
    assert!(
        pipes
            .iter()
            .all(|&p| world.get::<Pipe>(p).expect("a pipe").network == first)
    );
    assert_ne!(world.get::<Pipe>(corner).expect("a pipe").network, first);
    let water = network::<Pipe>(&world, pump);
    assert_eq!((water.capacity, water.pieces, water.contents), (300, 3, 30));
    assert_eq!(network::<Pipe>(&world, oil).fluid, 1);
    for _ in 0..20 {
        step_networks(&mut world);
    }
    let water = network::<Pipe>(&world, pump);
    assert_eq!(water.contents, 300, "full");
    assert_eq!(water.supplied, 0.0, "nothing went in");
}

#[test]
fn drains_short_of_fluid_share_what_there_is() {
    let mut world = World::default();
    let pump = pipe(&mut world, 0.0, 0.0, 10);
    pipe(&mut world, 1.0, 0.0, -15);
    let drain = pipe(&mut world, 2.0, 0.0, -25);
    step_networks(&mut world);
    let drained = network::<Pipe>(&world, pump);
    assert_eq!(drained.contents, 0);
    assert_eq!(drained.satisfied, 0.25, "10 of 40");
    // Raising the pump's flow and turning off a drain change the sums without a rebuild.
    let work_before = work::<Pipe>(&world);
    let before = world.get::<Pipe>(pump).expect("a pipe").network;
    world.get_mut::<Pipe>(pump).expect("a pipe").flow = 50;
    step_networks(&mut world);
    assert_eq!(world.get::<Pipe>(pump).expect("a pipe").network, before);
    assert_eq!(network::<Pipe>(&world, pump).contents, 10);
    world.get_mut::<Pipe>(drain).expect("a pipe").flow = 0;
    step_networks(&mut world);
    assert_eq!(network::<Pipe>(&world, pump).contents, 45);
    assert_eq!(world.get::<Pipe>(pump).expect("a pipe").network, before);
    assert_eq!(work::<Pipe>(&world), work_before);
}

#[test]
fn a_network_cut_in_two_shares_its_fluid_by_capacity_and_joined_again_pools_it() {
    let mut world = World::default();
    let pipes: Vec<Entity> = (0..5).map(|x| pipe(&mut world, x as f32, 0.0, 0)).collect();
    step_networks(&mut world);
    let whole = world
        .get::<Pipe>(pipes[0])
        .expect("a pipe")
        .network
        .expect("one");
    world.get_mut::<PipeNetwork>(whole).expect("there").contents = 301;
    step_networks(&mut world);
    // Cutting the middle leaves 2 pipes and 2, holding 301 of 400: 150 each, and the rest to the
    // part of the least ID, which keeps the network's entity.
    world.despawn(pipes[2]).expect("alive");
    step_networks(&mut world);
    assert_eq!(count::<PipeNetwork>(&world), 2);
    let least = [0, 1, 3, 4]
        .into_iter()
        .min_by_key(|&n| world.id(pipes[n]))
        .expect("four");
    let (first, other) = if least < 2 { (0, 4) } else { (4, 0) };
    let kept = network::<Pipe>(&world, pipes[first]).clone();
    let made = network::<Pipe>(&world, pipes[other]).clone();
    assert_eq!(
        world.get::<Pipe>(pipes[first]).expect("a pipe").network,
        Some(whole)
    );
    assert_eq!(
        (kept.contents, kept.capacity),
        (151, 200),
        "the rest to the least ID's"
    );
    assert_eq!((made.contents, made.capacity), (150, 200));
    // A pipe put back joins them, pooling theirs, in the network of the least ID.
    let back = pipe(&mut world, 2.0, 0.0, 0);
    step_networks(&mut world);
    assert_eq!(count::<PipeNetwork>(&world), 1);
    assert_eq!(
        world.get::<Pipe>(back).expect("a pipe").network,
        Some(whole)
    );
    assert_eq!(network::<Pipe>(&world, back).contents, 301);
    // What a network holds past its pipes' capacity after a cut is lost.
    world.get_mut::<PipeNetwork>(whole).expect("there").contents = 500;
    step_networks(&mut world);
    world.despawn(back).expect("alive");
    step_networks(&mut world);
    let held = [0, 4].map(|n| network::<Pipe>(&world, pipes[n]).contents);
    assert_eq!(held, [200, 200]);
}

#[test]
fn power_covers_what_its_producers_make_and_poles_reach_far() {
    let mut world = World::default();
    let pole = Power {
        reach: 6.0,
        ..Power::default()
    };
    let generator = Power {
        produce: 100,
        ..Power::default()
    };
    let machine = Power {
        consume: 80,
        ..Power::default()
    };
    let poles = [0.0, 6.0, 12.0].map(|x| world.spawn((at(x, 0.0), pole.clone())));
    let generator = world.spawn((at(-3.0, 0.0), generator));
    let machines = [10.0, 14.0].map(|x| world.spawn((at(x, 2.0), machine.clone())));
    let alone = world.spawn((at(30.0, 0.0), machine.clone()));
    step_networks(&mut world);
    assert_eq!(count::<PowerNetwork>(&world), 2);
    let grid = network::<Power>(&world, poles[0]);
    assert_eq!((grid.produce, grid.consume, grid.pieces), (100, 160, 6));
    assert_eq!((grid.satisfied, grid.load), (0.625, 1.0));
    for piece in [generator, machines[0], machines[1], poles[2]] {
        let network = world.get::<Power>(piece).expect("a piece").network;
        assert_eq!(
            network,
            world.get::<Power>(poles[0]).expect("a pole").network
        );
    }
    let alone = network::<Power>(&world, alone);
    assert_eq!((alone.satisfied, alone.load), (0.0, 0.0));
    // A machine turned off lightens the load.
    world
        .get_mut::<Power>(machines[1])
        .expect("a piece")
        .consume = 0;
    step_networks(&mut world);
    let grid = network::<Power>(&world, poles[0]);
    assert_eq!((grid.satisfied, grid.load), (1.0, 0.8));
}

/// Pieces moved, added and taken away step alike in a world and its copy, which looks at them
/// afresh, and in a scene of them loaded.
#[test]
fn networks_step_alike_in_copies_and_scenes() {
    let mut world = World::default();
    let mut pieces: Vec<Entity> = (0..40)
        .map(|n| pipe(&mut world, (n % 8) as f32, (n / 8) as f32, n % 7 - 3))
        .collect();
    step_networks(&mut world);
    let mut copy = world.clone();
    for tick in 0..60u32 {
        let entity = pieces[(tick as usize * 7) % pieces.len()];
        for world in [&mut world, &mut copy] {
            match tick % 4 {
                0 => world.despawn(entity).expect("alive"),
                1 => _ = pipe(world, (tick % 9) as f32, 6.0, 2),
                2 => {
                    world
                        .get_mut::<Transform>(entity)
                        .expect("a pipe")
                        .translation
                        .y += 1.0
                }
                _ => world.get_mut::<Pipe>(entity).expect("a pipe").flow -= 1,
            }
            step_networks(world);
        }
        assert_eq!(world.hash(), copy.hash(), "tick {tick}");
        pieces = world.query::<(Entity, &Pipe)>().map(|(e, _)| e).collect();
        pieces.sort_by_key(|&e| world.id(e));
    }
    let networks = world.query::<(Entity, &PipeNetwork)>().map(|(e, _)| e);
    let roots: Vec<Entity> = pieces.iter().copied().chain(networks).collect();
    let scene = world.save_scene(&roots).expect("saved");
    let mut loaded = World::default();
    loaded.register::<Transform>().expect("registered");
    loaded.register::<Pipe>().expect("registered");
    loaded.register::<PipeNetwork>().expect("registered");
    loaded.load_scene(&scene).expect("loaded");
    step_networks(&mut world);
    step_networks(&mut loaded);
    let sum = |world: &World| {
        let networks = world.query::<&PipeNetwork>();
        networks
            .map(|n| (n.contents, n.capacity))
            .collect::<Vec<_>>()
    };
    let (mut a, mut b) = (sum(&world), sum(&loaded));
    a.sort_unstable();
    b.sort_unstable();
    assert_eq!(a, b);
}

/// A network whose pieces all go, and one an entity was given by hand, go alike in a world and a
/// copy that looks afresh.
#[test]
fn networks_no_piece_names_go_alike_in_copies() {
    let mut world = World::default();
    let lone = pipe(&mut world, 0.0, 0.0, 1);
    let kept = pipe(&mut world, 5.0, 0.0, 1);
    step_networks(&mut world);
    let mut copy = world.clone();
    for world in [&mut world, &mut copy] {
        world.despawn(lone).expect("alive");
        step_networks(world);
        assert_eq!(count::<PipeNetwork>(world), 1);
        world.spawn(PipeNetwork::default());
        step_networks(world);
        assert_eq!(count::<PipeNetwork>(world), 1);
        assert_eq!(network::<Pipe>(world, kept).contents, 3);
    }
    assert_eq!(world.hash(), copy.hash());
}

/// Networks whose entities are parent and child, as a scene, a snapshot or a host's world can
/// hold, go alike in a world and its copy. The parent, of the lesser ID, goes first and takes its
/// child along: the world drops both as a change leaves them without pieces, and the copy, which
/// looks afresh, as no piece names them.
#[test]
fn networks_one_the_others_child_go_alike_in_copies() {
    let mut world = World::default();
    let pipes = [0.0, 5.0].map(|x| pipe(&mut world, x, 0.0, 0));
    step_networks(&mut world);
    let named = |world: &World, pipe| world.get::<Pipe>(pipe).expect("a pipe").network;
    let mut networks = pipes.map(|pipe| named(&world, pipe).expect("in a network"));
    networks.sort_by_key(|&network| world.id(network));
    let [parent, child] = networks;
    world.set_parent(child, Some(parent)).expect("alive");
    let mut copy = world.clone();
    for world in [&mut world, &mut copy] {
        for pipe in pipes {
            world.despawn(pipe).expect("alive");
        }
        step_networks(world);
        assert_eq!(count::<PipeNetwork>(world), 0);
    }
    assert_eq!(world.hash(), copy.hash());
}

/// A piece moving between tables, as one does that sleeps or wakes, keeps its network without a
/// rebuild, and what it draws still counts. Taking an end piece away as another joins floods only
/// the new piece. A copy, which looks afresh, steps alike throughout.
#[test]
fn pieces_moving_between_tables_keep_their_networks() {
    let mut world = World::default();
    let pieces: Vec<Entity> = (0..8)
        .map(|x| {
            let power = Power {
                produce: if x == 0 { 100 } else { 0 },
                consume: 10,
                ..Power::default()
            };
            world.spawn((at(x as f32, 0.0), power))
        })
        .collect();
    step_networks(&mut world);
    let mut copy = world.clone();
    let before = work::<Power>(&world);
    for tick in 0..16 {
        let piece = pieces[1 + tick % 7];
        for world in [&mut world, &mut copy] {
            if tick % 2 == 0 {
                world.sleep(piece, None).expect("alive");
            } else {
                world.wake(piece).expect("alive");
            }
            world.get_mut::<Power>(piece).expect("alive").consume = tick as u32;
            step_networks(world);
        }
        assert_eq!(world.hash(), copy.hash(), "tick {tick}");
    }
    assert_eq!(
        work::<Power>(&world),
        before,
        "moves between tables flood nothing"
    );
    let asked: u64 = pieces
        .iter()
        .map(|&p| u64::from(world.get::<Power>(p).expect("alive").consume))
        .sum();
    assert_eq!(network::<Power>(&world, pieces[0]).consume, asked);
    for world in [&mut world, &mut copy] {
        world.despawn(pieces[7]).expect("alive");
        world.spawn((at(7.0, 0.0), Power::default()));
        step_networks(world);
    }
    assert_eq!(
        work::<Power>(&world),
        [before[0], before[1] + 1],
        "a piece gone from an end and one new flood only the new piece"
    );
    assert_eq!(network::<Power>(&world, pieces[0]).pieces, 8);
    assert_eq!(world.hash(), copy.hash());
}

/// How many times `world`'s networks of pieces of kind `P` were made whole, and how many pieces
/// changes flooded since.
fn work<P: Piece>(world: &World) -> [u64; 2] {
    let networks = world.resource::<Networks<P>>().expect("kept");
    [networks.rebuilt, networks.flooded]
}

/// A change costs the networks it touches: a pipe joining a long row floods itself alone, and one
/// cutting a short row in two leaves the long row untouched and floods at most the short row's
/// remaining pipes (only its split-off half when the surviving half holds its least ID).
#[test]
fn a_change_floods_only_the_networks_it_touches() {
    let mut world = World::default();
    (0..500).for_each(|x| _ = pipe(&mut world, x as f32, 0.0, 0));
    let short: Vec<Entity> = (0..5)
        .map(|x| pipe(&mut world, x as f32, 10.0, 0))
        .collect();
    step_networks(&mut world);
    let [rebuilt, flooded] = work::<Pipe>(&world);
    let joined = pipe(&mut world, 500.0, 0.0, 0);
    step_networks(&mut world);
    assert_eq!(
        work::<Pipe>(&world),
        [rebuilt, flooded + 1],
        "a pipe joined"
    );
    assert_eq!(network::<Pipe>(&world, joined).pieces, 501);
    world.despawn(short[2]).expect("alive");
    step_networks(&mut world);
    let [rebuilt_after, flooded_after] = work::<Pipe>(&world);
    assert_eq!(rebuilt_after, rebuilt, "no rebuild");
    assert!(
        flooded_after == flooded + 3 || flooded_after == flooded + 5,
        "cutting the 5-pipe row floods only its split-off half (2) or the remaining row (4), got {}",
        flooded_after - flooded - 1
    );
    assert_eq!(count::<PipeNetwork>(&world), 3);
}

/// Fluid poured past a network's capacity, or left past it as a pipe's capacity falls, spills at
/// the next tick, in a world and alike in its copy, which makes its networks afresh.
#[test]
fn fluid_past_capacity_spills_alike_in_a_world_and_its_copy() {
    let mut world = World::default();
    let pipes = [0.0, 1.0].map(|x| pipe(&mut world, x, 0.0, 0));
    step_networks(&mut world);
    let whole = world.get::<Pipe>(pipes[0]).expect("a pipe").network;
    let whole = whole.expect("in a network");
    world.get_mut::<PipeNetwork>(whole).expect("there").contents = 500;
    let mut copy = world.clone();
    step_networks(&mut world);
    step_networks(&mut copy);
    assert_eq!(
        network::<Pipe>(&world, pipes[0]).contents,
        200,
        "poured past"
    );
    assert_eq!(world.hash(), copy.hash(), "poured past");
    world.get_mut::<Pipe>(pipes[1]).expect("a pipe").capacity = 0;
    let mut copy = world.clone();
    step_networks(&mut world);
    step_networks(&mut copy);
    assert_eq!(
        network::<Pipe>(&world, pipes[0]).contents,
        100,
        "capacity fell"
    );
    assert_eq!(world.hash(), copy.hash(), "capacity fell");
}

/// A piece past the index's chunks, which no look finds, still reaches back into it: a pipe new
/// within its reach joins its network, as in a copy made afresh.
#[test]
fn a_piece_past_the_index_reaches_pieces_new_in_it() {
    let mut world = World::default();
    let far = Pipe {
        reach: 1e12,
        ..Pipe::default()
    };
    let far = world.spawn((at(1e11, 0.0), far));
    pipe(&mut world, 0.0, 0.0, 0);
    step_networks(&mut world);
    let new = pipe(&mut world, 5.0, 5.0, 0);
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    let named = |piece| world.get::<Pipe>(piece).expect("a pipe").network;
    assert_eq!(named(new), named(far));
}

/// A rebuild skips a piece only a wrong index holds, one it didn't find, after a debug assertion.
#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "the index holds only pieces found or kept")
)]
fn a_rebuild_skips_a_piece_only_a_wrong_index_holds() {
    let mut world = World::default();
    let kept = pipe(&mut world, 0.0, 0.0, 0);
    let taken = pipe(&mut world, 1.0, 0.0, 0);
    world.chunk_index::<Pipe>();
    // Not brought up to date again, the index still holds the pipe taken.
    world.remove::<Pipe>(taken).expect("alive");
    world.insert_resource(Networks::<Pipe>::default());
    world.resource_scope(|world, networks: &mut Networks<Pipe>| networks.update(world));
    assert_eq!(network::<Pipe>(&world, kept).pieces, 1);
}

/// A change that meets a piece of its kind in a network it didn't reach, as only lost tracking
/// leaves, makes every network whole instead, after a debug assertion. So it doesn't part from a
/// copy.
#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "a network out of a change's reach")
)]
fn a_change_that_misses_a_network_it_reaches_makes_every_network_whole() {
    let mut world = World::default();
    let missed = pipe(&mut world, 5.0, 0.0, 0);
    step_networks(&mut world);
    // Tracking lost: the pipe is kept as of another fluid, so the next change doesn't reach it.
    let networks = world.resource_mut::<Networks<Pipe>>().expect("kept");
    networks.pieces[missed.slot()].kind = 1;
    pipe(&mut world, 4.0, 0.0, 0);
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(work::<Pipe>(&world)[0], 2, "made whole again");
}

/// A seeded xorshift, so a run's changes are the same each time.
#[derive(Clone)]
struct Random(u64);

impl Random {
    /// A number below `n`.
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    /// A place on a tile of a 14 by 14 square, a quarter of them off the tiles' middles.
    fn at(&mut self) -> Transform {
        let off = if self.below(4) == 0 { 0.5 } else { 0.0 };
        at(self.below(14) as f32 + off, self.below(14) as f32)
    }

    /// A place the index doesn't hold: past `i32`'s chunks, or NaN.
    fn far(&mut self) -> Transform {
        let x = [1e11, -1e11, f32::NAN][self.below(3) as usize];
        at(x, self.below(14) as f32)
    }

    /// A reach at the edges: NaN, negative, none, or past every place, from far too.
    fn odd_reach(&mut self) -> f32 {
        [f32::NAN, -1.0, 0.0, 1e12, f32::INFINITY][self.below(5) as usize]
    }

    fn pipe(&mut self) -> Pipe {
        Pipe {
            capacity: [0, 50, 100][self.below(3) as usize],
            fluid: self.below(2) as u32,
            flow: self.below(11) as i32 - 5,
            reach: [1.0, 1.5][self.below(2) as usize],
            network: None,
        }
    }

    fn power(&mut self) -> Power {
        Power {
            produce: self.below(3) as u32 * 50,
            consume: self.below(4) as u32 * 20,
            reach: [1.0, 1.5, 4.0][self.below(3) as usize],
            network: None,
        }
    }
}

/// Every piece's and network's component of kind `P`, by ID, to compare worlds field for field.
type State<P> = (Vec<(EntityId, P)>, Vec<(EntityId, <P as Piece>::Network)>);

fn state<P: Piece + Clone>(world: &World) -> State<P>
where
    P::Network: Clone,
{
    let id = |entity| world.id(entity).expect("alive");
    let mut pieces: Vec<_> = (world.query::<(Entity, &P)>())
        .map(|(entity, piece)| (id(entity), piece.clone()))
        .collect();
    let mut networks: Vec<_> = (world.query::<(Entity, &P::Network)>())
        .map(|(entity, network)| (id(entity), network.clone()))
        .collect();
    pieces.sort_by_key(|&(id, _)| id);
    networks.sort_by_key(|&(id, _)| id);
    (pieces, networks)
}

/// One of the changes a game makes to pieces, picked at random: one added, taken away, moved,
/// changed in reach, kind or flow, put to sleep or woken, parented or made a root again, or given
/// a network's name; its piece or transform taken away or given; a network's entity despawned,
/// stripped of its component or edited, or another entity given one; or fluid poured past a
/// network's capacity. Reaches may be NaN, negative or past every place, and places past the
/// index's chunks.
///
/// Returns whether it may make every network whole again: a piece given to an entity, or a
/// network's entity despawned, stripped or given to another.
fn change(world: &mut World, random: &mut Random) -> bool {
    let id = |world: &World, entity| world.id(entity).expect("alive");
    let mut pieces: Vec<(EntityId, Entity)> = (world.query::<(Entity, &Pipe)>())
        .map(|(entity, _)| entity)
        .chain(world.query::<(Entity, &Power)>().map(|(entity, _)| entity))
        .map(|entity| (id(world, entity), entity))
        .collect();
    pieces.sort_unstable();
    if pieces.is_empty() {
        world.spawn((random.at(), random.pipe()));
        return false;
    }
    let picked = pieces[random.below(pieces.len() as u64) as usize].1;
    let other = pieces[random.below(pieces.len() as u64) as usize].1;
    match random.below(18) {
        0 | 1 => _ = world.spawn((random.at(), random.pipe())),
        2 | 3 => _ = world.spawn((random.at(), random.power())),
        4..=6 => world.despawn(picked).expect("alive"),
        // Given a transform, or one put in place of its own.
        7 => world.insert(picked, random.at()).expect("alive"),
        8 => {
            if let Some(at) = world.get_mut::<Transform>(picked) {
                at.translation.x += 1.0;
            }
        }
        9 => {
            if let Some(pipe) = world.get_mut::<Pipe>(picked) {
                pipe.fluid = 1 - pipe.fluid;
            } else {
                let power = world.get_mut::<Power>(picked).expect("a piece");
                power.reach = [0.5, 1.0, 1.5, 4.0][random.below(4) as usize];
            }
        }
        10 => {
            let flow = random.below(11) as i32 - 5;
            if let Some(pipe) = world.get_mut::<Pipe>(picked) {
                pipe.flow = flow;
                pipe.capacity = [0, 50, 100][random.below(3) as usize];
            } else {
                let power = world.get_mut::<Power>(picked).expect("a piece");
                power.consume = flow.unsigned_abs() * 10;
            }
        }
        11 => match world.get::<crate::Asleep>(picked) {
            Some(_) => _ = world.wake(picked).expect("alive"),
            None => world.sleep(picked, None).expect("alive"),
        },
        12 => match random.below(3) {
            // A child isn't a piece: its place is its parent's.
            0 => {
                let parent = world.get::<Parent>(picked).is_some();
                let to = (!parent).then_some(other).filter(|&other| other != picked);
                _ = world.set_parent(picked, to);
            }
            // A new piece named its network, as one copied from another is.
            1 => {
                let at = random.at();
                match world.get::<Pipe>(picked).cloned() {
                    Some(pipe) => _ = world.spawn((at, pipe)),
                    None => {
                        let power = world.get::<Power>(picked).cloned();
                        world.spawn((at, power.expect("a piece")));
                    }
                }
            }
            _ => {
                let pipe = world.get::<Pipe>(picked).and_then(|pipe| pipe.network);
                if let Some(network) = pipe.and_then(|n| world.get_mut::<PipeNetwork>(n)) {
                    network.contents = network.capacity + 50;
                }
            }
        },
        13 => {
            let reach = random.odd_reach();
            if let Some(pipe) = world.get_mut::<Pipe>(picked) {
                pipe.reach = reach;
            } else {
                world.get_mut::<Power>(picked).expect("a piece").reach = reach;
            }
        }
        // A piece the index doesn't hold, moved there or new, which may reach back into it.
        14 => match random.below(3) {
            0 => world.insert(picked, random.far()).expect("alive"),
            1 => {
                let reach = [1.0, 1e12][random.below(2) as usize];
                world.spawn((
                    random.far(),
                    Pipe {
                        reach,
                        ..random.pipe()
                    },
                ));
            }
            _ => {
                let reach = [1.0, 1e12][random.below(2) as usize];
                world.spawn((
                    random.far(),
                    Power {
                        reach,
                        ..random.power()
                    },
                ));
            }
        },
        15 => match random.below(4) {
            0 => {
                if world.remove::<Pipe>(picked).expect("alive").is_none() {
                    world.remove::<Power>(picked).expect("alive");
                }
            }
            1 => _ = world.remove::<Transform>(picked).expect("alive"),
            // Given a piece of the other kind, or of its own anew: a copy of another's, which
            // names that one's network, or a new one.
            2 => {
                let pipe = world.get::<Pipe>(other).cloned();
                let pipe = pipe.unwrap_or_else(|| random.pipe());
                world.insert(picked, pipe).expect("alive");
                return true;
            }
            _ => {
                let power = world.get::<Power>(other).cloned();
                let power = power.unwrap_or_else(|| random.power());
                world.insert(picked, power).expect("alive");
                return true;
            }
        },
        _ => {
            let networks = (world.query::<(Entity, &PipeNetwork)>())
                .map(|(entity, _)| entity)
                .chain(
                    world
                        .query::<(Entity, &PowerNetwork)>()
                        .map(|(entity, _)| entity),
                );
            let mut networks: Vec<(EntityId, Entity)> =
                networks.map(|entity| (id(world, entity), entity)).collect();
            networks.sort_unstable();
            let at = random.below(networks.len().max(1) as u64) as usize;
            let Some(&(_, network)) = networks.get(at) else {
                return false;
            };
            match random.below(4) {
                0 => world.despawn(network).expect("alive"),
                1 => {
                    if world
                        .remove::<PipeNetwork>(network)
                        .expect("alive")
                        .is_none()
                    {
                        world.remove::<PowerNetwork>(network).expect("alive");
                    }
                }
                // Edited: what it holds is poured, the rest set again at the next tick.
                2 => {
                    if let Some(pipes) = world.get_mut::<PipeNetwork>(network) {
                        pipes.contents = random.below(400);
                        pipes.pieces += 1;
                    } else {
                        let power = world.get_mut::<PowerNetwork>(network).expect("one");
                        power.produce += 7;
                        power.satisfied = 0.5;
                    }
                    return false;
                }
                // Another entity given one: a new one, without children. A rebuild despawns
                // such entities by ID, and a parent despawned first takes its children along.
                _ => match random.below(2) {
                    0 => _ = world.spawn(PipeNetwork::default()),
                    _ => _ = world.spawn(PowerNetwork::default()),
                },
            }
            return true;
        }
    }
    false
}

/// Random changes to pipes and power keep their networks as a copy's made afresh, field for field
/// and hash for hash, and as a copy's made mid-run and changed alike. After the first step,
/// networks are made whole again only after a change that may make them so.
fn changed_at_random(seed: u64, changes: u32) -> crate::ecs::WorldHash {
    let mut random = Random(seed);
    let mut world = World::seeded(seed);
    for _ in 0..120 {
        world.spawn((random.at(), random.pipe()));
        world.spawn((random.at(), random.power()));
    }
    step_networks(&mut world);
    let mut copy = world.clone();
    for at in 0..changes {
        if at % 50 == 25 {
            copy = world.clone();
        }
        let mut may = false;
        for _ in 0..1 + random.below(3) {
            change(&mut copy, &mut random.clone());
            may |= change(&mut world, &mut random);
        }
        let before = [work::<Pipe>(&world)[0], work::<Power>(&world)[0]];
        let mut afresh = world.clone();
        step_networks(&mut world);
        step_networks(&mut copy);
        step_networks(&mut afresh);
        let seen = |world: &World| (state::<Pipe>(world), state::<Power>(world));
        let kept = (seen(&world), world.hash());
        for other in [&afresh, &copy] {
            // A NaN reach differs from itself, so states that differ are compared as text too,
            // which prints floats exactly.
            let other = (seen(other), other.hash());
            if kept.0 != other.0 {
                assert_eq!(
                    format!("{:?}", kept.0),
                    format!("{:?}", other.0),
                    "change {at}"
                );
            }
            assert_eq!(kept.1, other.1, "change {at}");
        }
        let rebuilt = [work::<Pipe>(&world)[0], work::<Power>(&world)[0]];
        assert!(may || rebuilt == before, "made whole at change {at}");
    }
    world.hash()
}

/// Networks kept up to date by changes equal networks made afresh after every change, on one
/// thread and on four, and from more seeds on one. The first seed's change 172 caught a pipe new
/// within reach of one past the index's chunks.
#[test]
fn networks_kept_by_changes_match_networks_made_afresh() {
    let run = || changed_at_random(0x2545_f491_4f6c_dd1d, 200);
    let hashes = [1, 4].map(|threads| crate::jobs::on_threads(threads, run));
    assert_eq!(hashes[0], hashes[1]);
    for seed in [7, 0x9e37_79b9_7f4a_7c15] {
        crate::jobs::on_threads(1, || changed_at_random(seed, 200));
    }
}

/// Merging two pipe networks each holding `u64::MAX` saturates cleanly instead of overflowing.
#[test]
fn merging_max_contents_pipe_networks_saturates() {
    for capacity in [100, 0] {
        let mut world = World::default();
        let spawn = |world: &mut World, x: f32| {
            world.spawn((
                at(x, 0.0),
                Pipe {
                    capacity,
                    ..Pipe::default()
                },
            ))
        };
        let left = spawn(&mut world, 0.0);
        let right = spawn(&mut world, 2.0);
        step_networks(&mut world);
        for p in [left, right] {
            let net = world.get::<Pipe>(p).expect("a pipe").network.expect("one");
            world.get_mut::<PipeNetwork>(net).expect("there").contents = u64::MAX;
        }
        let bridge = spawn(&mut world, 1.0);
        step_networks(&mut world);
        assert_eq!(count::<PipeNetwork>(&world), 1);
        assert_eq!(
            network::<Pipe>(&world, bridge).contents,
            u64::from(capacity) * 3
        );
    }
}

/// Out-of-index pieces (far ±1e11 and NaN) connect via `outside` without widening `most`, and
/// moving one into the index updates `most`.
#[test]
fn oob_piece_does_not_widen_most() {
    let mut world = World::default();
    let origin = pipe(&mut world, 0.0, 0.0, 0);
    let far_pipe = |reach: f32| Pipe {
        reach,
        ..Pipe::default()
    };
    let far_pos = world.spawn((at(1e11, 0.0), far_pipe(1e12)));
    let far_neg = world.spawn((at(-1e11, 0.0), far_pipe(1e12)));
    let nan_piece = world.spawn((at(f32::NAN, 0.0), far_pipe(1e12)));
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(
        world.resource::<Networks<Pipe>>().expect("kept").most,
        1.0,
        "rebuild ignores out-of-index reaches in most"
    );
    let named = |w: &World, p| w.get::<Pipe>(p).expect("a pipe").network;
    assert_eq!(named(&world, far_pos), named(&world, origin));
    assert_eq!(named(&world, far_neg), named(&world, origin));
    assert_ne!(named(&world, nan_piece), named(&world, origin));
    assert_eq!(world.hash(), afresh.hash());
    // Adding another out-of-index piece and an indexed piece in `rejoin` still does not widen `most`.
    let far_new = world.spawn((at(2e11, 0.0), far_pipe(1e12)));
    let near_new = pipe(&mut world, 5.0, 5.0, 0);
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(
        world.resource::<Networks<Pipe>>().expect("kept").most,
        1.0,
        "rejoin ignores out-of-index reaches in most"
    );
    assert_eq!(named(&world, far_new), named(&world, origin));
    assert_eq!(named(&world, near_new), named(&world, origin));
    assert_eq!(world.hash(), afresh.hash());
    // Moving an out-of-index piece into the index widens `most` to its reach.
    world.insert(far_pos, at(2.0, 0.0)).expect("alive");
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(
        world.resource::<Networks<Pipe>>().expect("kept").most,
        f64::from(1e12_f32),
        "moving into the index updates most"
    );
    assert_eq!(world.hash(), afresh.hash());
}

/// Removing an interior piece, removing the least-ID piece, and moving an interior piece in a
/// 32x32 reach-1.5 grid keep the network whole without flooding it, matching `afresh` hash-for-hash.
#[test]
fn non_splitting_removal_and_move_do_not_flood_network() {
    let mut world = World::default();
    let mut grid = Vec::with_capacity(32 * 32);
    for y in 0..32 {
        for x in 0..32 {
            grid.push(world.spawn((
                at(x as f32, y as f32),
                Pipe {
                    reach: 1.5,
                    ..Pipe::default()
                },
            )));
        }
    }
    step_networks(&mut world);
    assert_eq!(count::<PipeNetwork>(&world), 1);
    let net = world
        .get::<Pipe>(grid[0])
        .expect("a pipe")
        .network
        .expect("one");
    world.get_mut::<PipeNetwork>(net).expect("there").contents = 77_777;
    step_networks(&mut world);
    let [rebuilt, flooded] = work::<Pipe>(&world);

    let least = *grid
        .iter()
        .min_by_key(|&&e| world.id(e).expect("alive"))
        .expect("non-empty");
    let interior = if grid[16 * 32 + 16] != least {
        grid[16 * 32 + 16]
    } else {
        grid[15 * 32 + 16]
    };

    // 1. Interior removal: 0 flooded.
    world.despawn(interior).expect("alive");
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(work::<Pipe>(&world), [rebuilt, flooded], "interior removal");
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(world.hash(), afresh.hash());

    // 2. Least-ID piece removal: 0 flooded.
    world.despawn(least).expect("alive");
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(work::<Pipe>(&world), [rebuilt, flooded], "least removal");
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(world.hash(), afresh.hash());

    // 3. Interior move (non-least piece): 1 flooded (only the moved piece).
    let next_least = world
        .query::<(Entity, &Pipe)>()
        .map(|(e, _)| e)
        .min_by_key(|&e| world.id(e).expect("alive"))
        .expect("non-empty");
    let mover = [grid[15 * 32 + 15], grid[14 * 32 + 15], grid[14 * 32 + 14]]
        .into_iter()
        .find(|&e| e != interior && e != least && e != next_least)
        .expect("mover");
    world
        .get_mut::<Transform>(mover)
        .expect("alive")
        .translation
        .x += 0.25;
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(
        work::<Pipe>(&world),
        [rebuilt, flooded + 1],
        "interior move floods only itself"
    );
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(world.hash(), afresh.hash());
}

fn place_pipe(world: &mut World, entity: Entity, x: f32, y: f32) {
    world.insert(entity, at(x, y)).expect("alive");
    world.insert(entity, Pipe::default()).expect("alive");
}

/// Cutting a bridge between a 500-piece block and a 2-piece tail with odd fluid floods only the
/// 2-piece tail and matches `afresh` state and hash.
#[test]
fn splitting_a_small_branch_floods_only_the_branch() {
    let mut world = World::default();
    let mut entities: Vec<Entity> = (0..503).map(|_| world.spawn(())).collect();
    entities.sort_by_key(|&e| world.id(e).expect("alive"));
    // Place the least IDs in the 500-piece block so the block keeps the network whole.
    for (i, &e) in entities[..500].iter().enumerate() {
        let (x, y) = ((i % 25) as f32, (i / 25) as f32);
        place_pipe(&mut world, e, x, y);
    }
    let bridge = entities[500];
    place_pipe(&mut world, bridge, 25.0, 10.0);
    for (offset, &e) in entities[501..503].iter().enumerate() {
        place_pipe(&mut world, e, 26.0 + offset as f32, 10.0);
    }
    let tail = entities[502];
    world.get_mut::<Pipe>(tail).expect("a pipe").capacity = 400;
    step_networks(&mut world);
    assert_eq!(count::<PipeNetwork>(&world), 1);
    let net = world
        .get::<Pipe>(entities[0])
        .expect("a pipe")
        .network
        .expect("one");
    world.get_mut::<PipeNetwork>(net).expect("there").contents = 12_345;
    step_networks(&mut world);
    let [rebuilt, flooded] = work::<Pipe>(&world);

    world.despawn(bridge).expect("alive");
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(count::<PipeNetwork>(&world), 2);
    assert_eq!(
        work::<Pipe>(&world),
        [rebuilt, flooded + 2],
        "only the 2-piece tail floods"
    );
    // The tail holds 500 of 50,500 units of capacity. The block's least ID keeps the remainder.
    let small = network::<Pipe>(&world, tail);
    assert_eq!((small.capacity, small.contents), (500, 122));
    assert_eq!(network::<Pipe>(&world, entities[0]).contents, 12_345 - 122);
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(world.hash(), afresh.hash());
}

/// A simultaneous split and lesser-ID piece joining the split-off branch reclaims the old network
/// entity for the branch while renaming the kept-whole block via its snapshotted list, matching
/// `afresh` hash-for-hash.
#[test]
fn split_off_reclaimed_by_lesser_id_matches_afresh() {
    let mut world = World::default();
    let mut entities: Vec<Entity> = (0..54).map(|_| world.spawn(())).collect();
    entities.sort_by_key(|&e| world.id(e).expect("alive"));
    // Reserve the overall smallest ID so it becomes a piece on the split tick.
    let lesser = entities[0];
    world.insert(lesser, at(12.0, 3.0)).expect("alive");
    // Next 50 entities form a 10x5 block (holding the initial network's least ID).
    let block = &entities[1..51];
    for (i, &e) in block.iter().enumerate() {
        let (x, y) = ((i % 10) as f32, (i / 10) as f32);
        place_pipe(&mut world, e, x, y);
    }
    let bridge = entities[51];
    place_pipe(&mut world, bridge, 10.0, 2.0);
    let tail = [entities[52], entities[53]];
    place_pipe(&mut world, tail[0], 11.0, 2.0);
    place_pipe(&mut world, tail[1], 12.0, 2.0);

    step_networks(&mut world);
    assert_eq!(count::<PipeNetwork>(&world), 1);
    let old_net = world
        .get::<Pipe>(block[0])
        .expect("a pipe")
        .network
        .expect("one");
    world
        .get_mut::<PipeNetwork>(old_net)
        .expect("there")
        .contents = 1_123;
    step_networks(&mut world);

    // Split the tail off while `lesser` joins the tail and reclaims `old_net`.
    world.despawn(bridge).expect("alive");
    world.insert(lesser, Pipe::default()).expect("alive");
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(count::<PipeNetwork>(&world), 2);
    assert_eq!(
        world.get::<Pipe>(lesser).expect("a pipe").network,
        Some(old_net),
        "lesser-ID component reclaims old network entity"
    );
    assert_ne!(
        world.get::<Pipe>(block[0]).expect("a pipe").network,
        Some(old_net),
        "kept-whole block gets a new network entity"
    );
    // The tail brings 2 of the 52 surviving pipes. The new pipe brings no fluid.
    assert_eq!(network::<Pipe>(&world, lesser).contents, 43);
    assert_eq!(network::<Pipe>(&world, block[0]).contents, 1_080);
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(world.hash(), afresh.hash());

    // Follow-up mutations verify the relinked doubly-linked lists remain intact.
    world.despawn(block[25]).expect("alive");
    world.despawn(tail[0]).expect("alive");
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(world.hash(), afresh.hash());
}

/// Removing two bridges in one tick splits a network into two small branches and one large block,
/// flooding only the two small branches and matching `afresh` state and hash.
#[test]
fn multi_removal_three_way_split_matches_afresh() {
    let mut world = World::default();
    let mut entities: Vec<Entity> = (0..209).map(|_| world.spawn(())).collect();
    entities.sort_by_key(|&e| world.id(e).expect("alive"));
    // 20x10 block holds the least IDs.
    let block = &entities[..200];
    for (i, &e) in block.iter().enumerate() {
        let (x, y) = ((i % 20) as f32, (i / 20) as f32);
        place_pipe(&mut world, e, x, y);
    }
    let bridge1 = entities[200];
    place_pipe(&mut world, bridge1, 20.0, 2.0);
    let branch1 = &entities[201..204];
    for (offset, &e) in branch1.iter().enumerate() {
        place_pipe(&mut world, e, 21.0 + offset as f32, 2.0);
    }
    let bridge2 = entities[204];
    place_pipe(&mut world, bridge2, 20.0, 7.0);
    let branch2 = &entities[205..209];
    for (offset, &e) in branch2.iter().enumerate() {
        place_pipe(&mut world, e, 21.0 + offset as f32, 7.0);
    }

    step_networks(&mut world);
    assert_eq!(count::<PipeNetwork>(&world), 1);
    let net = world
        .get::<Pipe>(block[0])
        .expect("a pipe")
        .network
        .expect("one");
    world.get_mut::<PipeNetwork>(net).expect("there").contents = 54_321;
    step_networks(&mut world);
    let [rebuilt, flooded] = work::<Pipe>(&world);

    world.despawn(bridge1).expect("alive");
    world.despawn(bridge2).expect("alive");
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(count::<PipeNetwork>(&world), 3);
    assert_eq!(
        work::<Pipe>(&world),
        [rebuilt, flooded + 7],
        "only the 3-piece and 4-piece branches flood"
    );
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(world.hash(), afresh.hash());

    // Follow-up removal in each component verifies intact lists across all three networks.
    world.despawn(block[105]).expect("alive");
    world.despawn(branch1[1]).expect("alive");
    world.despawn(branch2[0]).expect("alive");
    let mut afresh = world.clone();
    step_networks(&mut world);
    step_networks(&mut afresh);
    assert_eq!(state::<Pipe>(&world), state::<Pipe>(&afresh));
    assert_eq!(world.hash(), afresh.hash());
}

/// Unkept network cleanup strips `P::Network` instead of despawning entities that also carry
/// `P::OtherNetwork`, detaches surviving `P::Network` / `P::OtherNetwork` descendants before
/// despawning, and cleans orphaned networks when `rows_of::<P>() == 0` without inserting
/// `Networks<P>` (matching cloned worlds).
#[test]
fn unkept_network_preserves_other_network_and_descendants_and_cleans_zero_piece_worlds() {
    // 1. Shared entity with unkept PipeNetwork + live PowerNetwork: strips PipeNetwork only.
    let mut world = World::default();
    let p1 = pipe(&mut world, 0.0, 0.0, 10);
    let pow = world.spawn((
        at(5.0, 0.0),
        Power {
            produce: 100,
            consume: 40,
            ..Power::default()
        },
    ));
    step_networks(&mut world);
    let power_net = world
        .get::<Power>(pow)
        .expect("power")
        .network
        .expect("net");
    world
        .insert(power_net, PipeNetwork::default())
        .expect("alive");
    let mut cloned = world.clone();
    step_networks(&mut world);
    step_networks(&mut cloned);
    assert!(world.contains(power_net), "shared entity survived");
    assert!(
        world.get::<PipeNetwork>(power_net).is_none(),
        "unkept PipeNetwork stripped"
    );
    assert!(
        world.get::<PowerNetwork>(power_net).is_some(),
        "live PowerNetwork preserved"
    );
    assert_eq!(
        world.get::<Power>(pow).expect("power").network,
        Some(power_net)
    );
    assert_eq!(count::<PipeNetwork>(&world), 1);
    assert_eq!(count::<PowerNetwork>(&world), 1);
    assert_eq!(world.hash(), cloned.hash(), "shared-entity clone parity");

    // 2. Symmetric: live PipeNetwork + unkept PowerNetwork -> strips PowerNetwork only.
    let pipe_net = world.get::<Pipe>(p1).expect("pipe").network.expect("net");
    world
        .insert(pipe_net, PowerNetwork::default())
        .expect("alive");
    let mut cloned = world.clone();
    step_networks(&mut world);
    step_networks(&mut cloned);
    assert!(world.contains(pipe_net));
    assert!(world.get::<PipeNetwork>(pipe_net).is_some());
    assert!(world.get::<PowerNetwork>(pipe_net).is_none());
    assert_eq!(
        world.hash(),
        cloned.hash(),
        "symmetric shared-entity parity"
    );

    // 3. Surviving PipeNetwork and PowerNetwork parented under an unkept PipeNetwork (including
    // through an intermediate non-network entity) are detached to root before despawn.
    let mut world = World::default();
    let p_a = pipe(&mut world, 0.0, 0.0, 10);
    let p_b = pipe(&mut world, 10.0, 0.0, 10);
    let pow = world.spawn((
        at(20.0, 0.0),
        Power {
            produce: 50,
            ..Power::default()
        },
    ));
    step_networks(&mut world);
    let net_a = world.get::<Pipe>(p_a).expect("p_a").network.expect("net");
    let net_b = world.get::<Pipe>(p_b).expect("p_b").network.expect("net");
    let net_pow = world.get::<Power>(pow).expect("pow").network.expect("net");
    // Parent net_b directly under net_a, and net_pow under an intermediate child of net_a.
    let mid = world.spawn(());
    world.set_parent(mid, Some(net_a)).expect("alive");
    world.set_parent(net_b, Some(net_a)).expect("alive");
    world.set_parent(net_pow, Some(mid)).expect("alive");
    // Despawn p_a so net_a becomes unkept and is despawned!
    world.despawn(p_a).expect("alive");
    let mut cloned = world.clone();
    step_networks(&mut world);
    step_networks(&mut cloned);
    assert!(!world.contains(net_a), "unkept parent despawned");
    assert!(!world.contains(mid), "intermediate non-network despawned");
    assert!(world.contains(net_b), "surviving child PipeNetwork rescued");
    assert!(
        world.contains(net_pow),
        "surviving grandchild PowerNetwork rescued"
    );
    assert!(matches!(world.parent(net_b), Ok(None)));
    assert!(matches!(world.parent(net_pow), Ok(None)));
    assert_eq!(world.get::<Pipe>(p_b).expect("p_b").network, Some(net_b));
    assert_eq!(world.get::<Power>(pow).expect("pow").network, Some(net_pow));
    assert_eq!(world.hash(), cloned.hash(), "rescued descendants parity");

    // 4. Zero-piece world without `Networks<Pipe>` resource still cleans orphaned `PipeNetwork`s
    // without allocating `Networks<Pipe>`, matching a world that had its last pipe despawned.
    let mut had_pipe = World::default();
    let p = pipe(&mut had_pipe, 0.0, 0.0, 5);
    step_networks(&mut had_pipe);
    had_pipe.despawn(p).expect("alive");
    let mut fresh = World::default();
    let orphan = fresh.spawn(PipeNetwork::default());
    let live_pow = fresh.spawn((
        at(0.0, 0.0),
        Power {
            produce: 10,
            ..Power::default()
        },
    ));
    step_networks(&mut fresh);
    assert!(!fresh.contains(orphan), "orphan PipeNetwork cleaned");
    assert!(
        fresh.resource::<Networks<Pipe>>().is_none(),
        "did not allocate Networks<Pipe> resource for zero-piece world"
    );
    assert!(fresh.get::<Power>(live_pow).expect("pow").network.is_some());

    // Zero-piece clone parity when all pipes were despawned before cloning.
    let mut cloned = had_pipe.clone();
    step_networks(&mut had_pipe);
    step_networks(&mut cloned);
    assert_eq!(count::<PipeNetwork>(&had_pipe), 0);
    assert_eq!(count::<PipeNetwork>(&cloned), 0);
    assert_eq!(had_pipe.hash(), cloned.hash(), "zero-piece clone parity");
}

/// `cleanup_unkept` detaches a surviving network child `K` under a despawning network `A` without
/// detaching surviving network grandchildren `C` parented under `K`.
#[test]
fn cleanup_unkept_preserves_surviving_network_grandchild_parent() {
    let mut world = World::default();
    let p_a = pipe(&mut world, 0.0, 0.0, 10);
    let p_k = pipe(&mut world, 10.0, 0.0, 10);
    let p_c2 = pipe(&mut world, 20.0, 0.0, 10);
    let pow_c = world.spawn((
        at(30.0, 0.0),
        Power {
            produce: 50,
            ..Power::default()
        },
    ));
    step_networks(&mut world);
    let net_a = world.get::<Pipe>(p_a).expect("p_a").network.expect("net");
    let net_k = world.get::<Pipe>(p_k).expect("p_k").network.expect("net");
    let net_c = world
        .get::<Power>(pow_c)
        .expect("pow_c")
        .network
        .expect("net");
    let net_c2 = world.get::<Pipe>(p_c2).expect("p_c2").network.expect("net");

    // Hierarchy: A (despawning) -> K (surviving) -> C (surviving PowerNetwork)
    //                                            -> mid (plain) -> C2 (surviving PipeNetwork)
    let mid = world.spawn(());
    world.set_parent(net_k, Some(net_a)).expect("alive");
    world.set_parent(net_c, Some(net_k)).expect("alive");
    world.set_parent(mid, Some(net_k)).expect("alive");
    world.set_parent(net_c2, Some(mid)).expect("alive");

    // Despawn p_a so net_a becomes unkept and is despawned.
    world.despawn(p_a).expect("alive");
    let mut cloned = world.clone();
    step_networks(&mut world);
    step_networks(&mut cloned);

    assert!(!world.contains(net_a), "unkept A despawned");
    assert!(world.contains(net_k), "surviving K kept");
    assert!(world.contains(net_c), "surviving C kept");
    assert!(world.contains(mid), "intermediate under surviving K kept");
    assert!(world.contains(net_c2), "surviving C2 kept");
    assert!(
        matches!(world.parent(net_k), Ok(None)),
        "K detached to root when A despawned"
    );
    assert!(
        matches!(world.parent(net_c), Ok(Some(parent)) if parent == net_k),
        "C kept its surviving parent K"
    );
    assert!(
        matches!(world.parent(mid), Ok(Some(parent)) if parent == net_k),
        "mid kept its surviving parent K"
    );
    assert!(
        matches!(world.parent(net_c2), Ok(Some(parent)) if parent == mid),
        "C2 kept its parent mid under surviving K"
    );
    assert_eq!(world.hash(), cloned.hash(), "grandchild hierarchy parity");
}
