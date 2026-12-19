//! The tile world probe: what a world made as it's explored costs.
//!
//! Run it in release, where its numbers mean something:
//!
//! ```sh
//! cargo test --release -p gg-engine --lib tile_world_probe -- --ignored --nocapture
//! ```
//!
//! It reports:
//!
//! - making a chunk, on one thread and on every core;
//! - a viewer (a [`StreamingSource`] of the default 512 units) crossing the world at 1,000 and
//!   10,000 units a second: chunks made and dropped a second, the median and worst tick's
//!   streaming, and the chunks and bytes kept;
//! - 10,000 chunks dug, a hole and a torch each, spread over 3.2 million tiles across and 6,400
//!   down: a snapshot file's world (`save_packed`) and a scene's text, their sizes and times, and
//!   loading the world back;
//! - a lockstep joiner's world of it: packed as the host sends it, then unpacked, loaded and its
//!   first chunks made around the joiner.

use std::time::Instant;

use gg_core::math::DVec3;

use crate::ecs::Measure;
use crate::tile_world::*;
use crate::{Component, Entity, StreamingSource, Tile, TileGen, Transform, World, jobs};

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1_000.0
}

fn generator() -> TileGen {
    TileGen {
        seed: 42,
        height: 1200,
        surface: 300,
        lava: 100,
        ..TileGen::default()
    }
}

fn spawn_world(world: &mut World) -> Entity {
    let legend = ['g', 'd', '#', 'o'].map(|symbol| Tile::new(symbol, 0).solid());
    let tiles = TileWorld {
        legend: legend.into_iter().collect(),
        ..TileWorld::default()
    };
    world.spawn((Transform::IDENTITY, tiles, generator()))
}

fn registered() -> World {
    let mut world = World::seeded(1);
    for registered in [
        world.register::<Transform>(),
        world.register::<TileWorld>(),
        world.register::<TileGen>(),
        world.register::<StreamingSource>(),
    ] {
        registered.expect("registered");
    }
    world
}

#[test]
#[ignore = "a measurement, run in release: see the module's docs"]
fn tile_world_probe() {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let generator = generator();
    let keys: Vec<ChunkKey> = (0..64)
        .flat_map(|y| (0..64).map(move |x| [x - 32, y]))
        .collect();
    for threads in [1, cores] {
        let made = jobs::on_threads(threads, || {
            let mut made = Made::default();
            made.renew(Some((&generator).into()));
            let start = Instant::now();
            made.want(&keys, 1, keys.len());
            ms(start)
        });
        let each = made * 1_000.0 / keys.len() as f64;
        println!("making a chunk on {threads:>2} threads: {each:.1} µs");
    }
    for speed in [1_000.0, 10_000.0] {
        let mut world = registered();
        spawn_world(&mut world);
        let at = |x: f64| Transform::from_translation(DVec3::new(x, -400.0, 0.0));
        let viewer = world.spawn((at(0.0), StreamingSource { radius: 512.0 }));
        stream(&mut world);
        let [made_before, dropped_before] = world.resource::<TileChunks>().expect("made").counts();
        let ticks = 600;
        let mut times: Vec<f64> = (1..=ticks)
            .map(|tick| {
                let x = speed * f64::from(tick) / 60.0;
                *world.get_mut::<Transform>(viewer).expect("alive") = at(x);
                let start = Instant::now();
                stream(&mut world);
                ms(start)
            })
            .collect();
        let chunks = world.resource::<TileChunks>().expect("made");
        let [made, dropped] = chunks.counts();
        let seconds = f64::from(ticks) / 60.0;
        let made = (made - made_before) as f64 / seconds;
        let dropped = (dropped - dropped_before) as f64 / seconds;
        times.sort_by(f64::total_cmp);
        let [median, worst] = [times[times.len() / 2], times[times.len() - 1]];
        println!(
            "a viewer at {speed} units/s: {made:.0} chunks made/s, {dropped:.0} dropped/s, tick \
             median {median:.2} ms, worst {worst:.2} ms; {} chunks kept in {:.1} MB",
            chunks.len(),
            chunks.bytes() as f64 / 1e6
        );
    }
    let mut world = registered();
    let entity = spawn_world(&mut world);
    let start = Instant::now();
    let tiles = world.get_mut::<TileWorld>(entity).expect("alive");
    for y in 0..100 {
        for x in 0..100 {
            // A hole dug, and a torch placed in it, in a chunk of its own.
            let at = [(x - 50) * 32_000 + 16, 400 + y * 64];
            tiles.carve(Some(&generator), TileWorld::middle(at), 3.0, ' ');
            tiles.set(Some(&generator), at, '*');
        }
    }
    let carved = ms(start);
    let tiles = world.get::<TileWorld>(entity).expect("alive");
    let changed: usize = tiles.edits.iter().map(|(_, tiles)| tiles.len()).sum();
    println!(
        "dug {} chunks, {changed} tiles, in {carved:.1} ms; edits hold {:.2} MB",
        tiles.edits.len(),
        tiles.heap_bytes() as f64 / 1e6
    );
    let start = Instant::now();
    let scene = world.save_scene(&[entity]).expect("saved");
    println!(
        "a scene's text: {:.2} MB in {:.1} ms",
        scene.len() as f64 / 1e6,
        ms(start)
    );
    let mut bytes = Vec::new();
    let start = Instant::now();
    world.save_packed(&mut bytes, None, false).expect("saved");
    let saved = ms(start);
    let start = Instant::now();
    let mut loaded = registered();
    loaded.load_packed(&bytes, true).expect("loaded");
    let load = ms(start);
    assert_eq!(loaded.hash(), world.hash(), "loaded alike");
    println!(
        "a snapshot file's world: {:.2} MB, saved in {saved:.1} ms, loaded in {load:.1} ms",
        bytes.len() as f64 / 1e6
    );
    let start = Instant::now();
    let packed = crate::net::pack_world(&bytes).expect("packed");
    let pack = ms(start);
    let start = Instant::now();
    let unpacked = crate::net::unpack_world(&packed, bytes.len()).expect("unpacked");
    let mut joiner = registered();
    joiner.load_packed(&unpacked, true).expect("loaded");
    let at = Transform::from_translation(DVec3::new(0.0, -400.0, 0.0));
    joiner.spawn((at, StreamingSource { radius: 512.0 }));
    stream(&mut joiner);
    let join = ms(start);
    let made = joiner.resource::<TileChunks>().expect("made").len();
    println!(
        "a joiner's world: {:.2} MB packed in {pack:.1} ms; unpacked, loaded and {made} chunks \
         made in {join:.1} ms",
        packed.len() as f64 / 1e6
    );
}
