//! The colony's tests that need snapshots: hauls restored from one go on as they would have.

use crate::layer::Context;
use crate::snapshot::{Of, Run, Snapshot};
use crate::{
    Entity, Haul, Job, PathGrid, Stock, Tick, Tile, TileMap, TileWorld, Transform, Walker, Worker,
    World, step_colony,
};

/// A yard of 40 by 20 tiles walled round, two workers, a stock of 30 items at each end and an
/// empty one in the middle, and hauls of 3 from each end into it.
fn yard(world: &mut World) -> Entity {
    let wall = "#".repeat(40);
    let open = format!("#{}#", ".".repeat(38));
    let rows = (0..20).map(|row| {
        if row == 0 || row == 19 {
            wall.clone()
        } else {
            open.clone()
        }
    });
    let map = TileMap {
        tiles: rows.collect(),
        legend: vec![Tile::new('#', 0).solid()].into(),
        ..TileMap::default()
    };
    let grid = world.spawn((Transform::IDENTITY, map, PathGrid::default()));
    for at in [[3, 3], [30, 15]] {
        let walker = Walker::on(Some(grid), at);
        world.spawn((Transform::IDENTITY, walker, Worker::of(1)));
    }
    let mut stock = |at: [i64; 2], count| {
        let placed = Transform::from_translation(TileWorld::middle(at).extend(0.0));
        let entity = world.spawn((
            placed,
            Stock {
                kind: 2,
                count,
                reserved: 0,
            },
        ));
        world.set_parent(entity, Some(grid)).expect("parented");
        entity
    };
    let ends = [stock([2, 2], 30), stock([37, 17], 30)];
    let middle = stock([20, 10], 0);
    for (n, from) in (0..8).zip(ends.into_iter().cycle()) {
        let at = if n % 2 == 0 { [2, 2] } else { [37, 17] };
        let job = Job {
            at,
            touch: true,
            work: 6,
            ..Job::default()
        };
        let haul = Haul {
            from: Some(from),
            into: Some(middle),
            to: [20, 10],
            count: 3,
        };
        world.spawn((job, haul));
    }
    middle
}

/// Whether a worker carries a load into `into` past its source tile, so dropping it spawns a new
/// pile rather than merging back into the source stock.
fn carried_to(world: &World, into: Entity) -> bool {
    world.query::<(&Walker, &Worker)>().any(|(walker, worker)| {
        let Some(job_entity) = worker.job else {
            return false;
        };
        let Some(haul) = world.get::<Haul>(job_entity) else {
            return false;
        };
        let Some(job) = world.get::<Job>(job_entity) else {
            return false;
        };
        worker.load > 0 && haul.into == Some(into) && walker.tile != job.at
    })
}

/// A run restored from a snapshot taken while workers carry goes on as the run does: each tick's
/// hash alike, and a load put down where its destination went alike, under the same ID.
#[test]
fn hauls_restored_from_a_snapshot_go_on_alike() {
    let mut cx = Context::seeded(1);
    let middle = yard(cx.world_mut());
    let mut number = 0;
    while !carried_to(cx.world(), middle) {
        step_colony(cx.world_mut(), Tick { number });
        number += 1;
        assert!(number < 400, "a load carried");
    }
    let of = Of {
        world: cx.world(),
        scenes: &cx.scene.scenes.files,
        cached: &cx.scene.scenes.cached,
        open: &cx.scene.scenes.open,
        scripts: &[],
        mods: &[],
        seen: None,
        took: false,
        sent: false,
        exposure: None,
    };
    let text = crate::snapshot::write(&of, &Run::Playing, "Tested", &[], number).expect("written");
    let snapshot = Snapshot::parse(text, "a test".to_owned(), "Tested").expect("read");
    let mut restored = Context::seeded(2);
    restored.load_restored(snapshot.added());
    snapshot
        .restore(restored.world_mut(), &[])
        .expect("restored");
    assert_eq!(restored.world().hash(), cx.world().hash());
    // The middle goes as its first load comes: the load is put down where its worker stands.
    for world in [cx.world_mut(), restored.world_mut()] {
        world.despawn(middle).expect("alive");
    }
    let piles = |world: &World| -> Vec<(crate::EntityId, Stock)> {
        let stocks = world.query::<(Entity, &Stock)>();
        stocks
            .filter_map(|(entity, stock)| Some((world.id(entity)?, *stock)))
            .collect()
    };
    for n in number..number + 300 {
        step_colony(cx.world_mut(), Tick { number: n });
        step_colony(restored.world_mut(), Tick { number: n });
        assert_eq!(restored.world().hash(), cx.world().hash(), "tick {n}");
    }
    let put = piles(cx.world());
    assert!(put.len() > 2, "both ends and loads put down: {put:?}");
    assert_eq!(piles(restored.world()), put);
    let held: u32 = put.iter().map(|(_, stock)| stock.count).sum();
    assert_eq!(held, 60, "the middle took nothing before it went");
}
