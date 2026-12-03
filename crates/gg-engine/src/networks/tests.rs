use super::*;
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
    pipe(&mut world, 2.0, 0.0, -25);
    step_networks(&mut world);
    let drained = network::<Pipe>(&world, pump);
    assert_eq!(drained.contents, 0);
    assert_eq!(drained.satisfied, 0.25, "10 of 40");
    // A drain turned off changes the sums without a rebuild.
    let before = world.get::<Pipe>(pump).expect("a pipe").network;
    world.get_mut::<Pipe>(pump).expect("a pipe").flow = 50;
    step_networks(&mut world);
    assert_eq!(world.get::<Pipe>(pump).expect("a pipe").network, before);
    assert_eq!(network::<Pipe>(&world, pump).contents, 10);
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

/// A piece moving between tables, as one does that sleeps or wakes, keeps its network without a
/// rebuild, and what it draws still counts. A piece gone as another comes in one tick rebuilds.
/// A copy, which looks afresh, steps alike throughout.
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
    let rebuilt = |world: &World| world.resource::<Networks<Power>>().expect("kept").rebuilt;
    let before = rebuilt(&world);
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
        rebuilt(&world),
        before,
        "moves between tables rebuild nothing"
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
        rebuilt(&world),
        before + 1,
        "a piece gone and one new rebuild"
    );
    assert_eq!(network::<Power>(&world, pieces[0]).pieces, 8);
    assert_eq!(world.hash(), copy.hash());
}
