//! A world's measure, with the simulations' components and resources in it.

use std::sync::Arc;

use gg_world::WorldInternal;

use crate::Prefab;
use crate::ecs::*;
use crate::reflect::{Ident, Value};
use crate::{
    Belt, BeltItem, BulletEmitter2D, Component, Name, Sand, SandCells, SwarmSpawner2D, TileWorld,
    Transform,
};

/// A component holding a string and a list, which a measure walks.
#[derive(Clone, Component)]
struct Note {
    text: String,
    marks: Vec<u32>,
}

/// A world's measure counts entities, components, strings, lists, belts' items and room, tile
/// edits, events and declared types, and grows with each.
#[test]
fn a_measure_counts_each_part_of_the_world() {
    let mut world = World::seeded(1);
    let mut kept = Measured::default();
    assert_eq!(
        world.measure(&mut kept),
        0,
        "an empty world measures nothing"
    );
    let plain = world.spawn(Transform::IDENTITY);
    let one = world.measure(&mut kept);
    assert!(one >= ENTITY_BYTES, "{one}");
    let note = world.spawn(Note {
        text: String::new(),
        marks: Vec::new(),
    });
    let noted = world.measure(&mut kept);
    world.get_mut::<Note>(note).expect("a note").text = "x".repeat(1000);
    let texted = world.measure(&mut kept);
    assert!(texted >= noted + 1000, "{noted} then {texted}");
    world.get_mut::<Note>(note).expect("a note").marks = vec![1; 100];
    assert!(world.measure(&mut kept) >= texted + 800);
    let line = world.spawn(Belt::default());
    let before = world.measure(&mut kept);
    let belt = world.get_mut::<Belt>(line).expect("a belt");
    belt.items.push(BeltItem { gap: 0, kind: 1 });
    belt.items.push(BeltItem { gap: 64, kind: 1 });
    assert!(world.measure(&mut kept) >= before + 2 * 8);
    // A belt counts the room it keeps for items, 8 bytes each, as soon as it's long.
    let before = world.measure(&mut kept);
    world.get_mut::<Belt>(line).expect("a belt").length = 1 << 20;
    let longer = world.measure(&mut kept);
    assert_eq!(longer - before, ((1 << 20) / 64 - 2048 / 64) * 8);
    let tiles = world.spawn((Transform::IDENTITY, TileWorld::default()));
    let before = world.measure(&mut kept);
    let tile_world = world.get_mut::<TileWorld>(tiles).expect("a tile world");
    for column in 0..100 {
        tile_world.set(None::<crate::Generator<'_>>, [column, 0], '#');
    }
    assert!(world.measure(&mut kept) >= before + 100 * 8);
    let before = world.measure(&mut kept);
    let event = Value::Struct(vec![(Ident::Borrowed("s"), Value::String("y".repeat(500)))]);
    world.send_value(plain, "Ping", event).expect("sent");
    assert!(world.measure(&mut kept) >= before + 500);
    // A declared type's default is held twice: as its slot and as its description's value.
    let before = world.measure(&mut kept);
    let default = Value::String("z".repeat(3000));
    let fields = vec![(Ident::Borrowed("s"), Kind::Text, default)];
    world.declare("Wide", "", fields).expect("declared");
    assert!(world.measure(&mut kept) >= before + 6000);
}

/// The engine's types that make more than their fields hold are walked row by row, which is
/// where a measure reads what they make, though some hold no string or list.
#[test]
fn the_engine_s_types_that_make_more_are_walked() {
    let mut world = World::seeded(1);
    let registered = world.register_all::<(Sand, Belt, TileWorld, crate::PathGrid)>();
    registered.expect("described");
    let registered = world.register_all::<(
        crate::TileGen,
        crate::TerrainGen,
        crate::BulletEmitter2D,
        crate::SwarmSpawner2D,
        crate::Swarmer2D,
    )>();
    registered.expect("described");
    for name in [
        "Sand",
        "Belt",
        "TileWorld",
        "PathGrid",
        "TileGen",
        "TerrainGen",
        "BulletEmitter2D",
        "SwarmSpawner2D",
        "Swarmer2D",
    ] {
        let id = world.component_named(name).expect("registered");
        let (makes, walks) = makes_and_walks(&world, id);
        assert!(makes, "{name}");
        assert!(walks, "{name}");
    }
}

/// A prefab's instance measures before it's spawned what it measures once spawned, though the
/// world has yet to register its root's `Transform` and `PrefabRoot`.
#[test]
fn a_prefab_s_instance_measures_alike_before_it_s_spawned() {
    let mut world = World::seeded(1);
    world.register::<Note>().expect("described");
    let mut scratch = world.scratch();
    let note = |text: &str, marks: Vec<u32>| Note {
        text: text.to_owned(),
        marks,
    };
    let root = scratch.spawn(note(&"n".repeat(100), vec![1, 2]));
    let child = scratch.spawn(note("", Vec::new()));
    scratch.set_parent(child, Some(root)).expect("parented");
    let text = scratch.save_scene(&[root]).expect("saved");
    let path = "notes.prefab";
    let assets = world.assets_mut();
    let prefab = assets.add_prefab(path.into(), path.into(), Some(text.into()));
    let counted = world.instance_bytes(prefab);
    assert!(world.component::<Transform>().is_none());
    assert!(world.component::<crate::PrefabRoot>().is_none());
    let spawned = prefab
        .spawn(&mut world, Transform::IDENTITY)
        .expect("spawned");
    let measured = world.measure_tree(&mut Measured::default(), spawned);
    assert_eq!(measured, counted);
}

/// A prefab's text, hand-written: a root named `root`, and under it a part for each of
/// `spawns`, holding a spawner of that prefab, by path, keeping that most.
fn spawning(spawns: &[(&str, u32)]) -> String {
    let root = "\"0000000000000a01\": (Name: (\"root\"))".to_owned();
    let parts = spawns.iter().enumerate().map(|(n, (prefab, most))| {
        format!(
            "\"{:016x}\": (SwarmSpawner2D: (prefab: Some(\"{prefab}\"), most: {most}), \
                 Parent: (\"0000000000000a01\"))",
            0xb01 + n
        )
    });
    let entities: Vec<String> = std::iter::once(root).chain(parts).collect();
    format!("(entities: {{{}}})\n", entities.join(", "))
}

/// A world that has loaded each of `prefabs`, a path and its text, and their handles.
fn with_prefabs<P: AsRef<str>>(prefabs: &[(P, String)]) -> (World, Vec<Prefab>) {
    let mut world = World::seeded(1);
    let registered = world.register_all::<(Transform, Name, SwarmSpawner2D)>();
    registered.expect("described");
    let assets = world.assets_mut();
    let loaded = prefabs.iter().map(|(path, text)| {
        let path: Arc<str> = path.as_ref().into();
        assets.add_prefab(path.clone(), path, Some(text.as_str().into()))
    });
    let loaded = loaded.collect();
    (world, loaded)
}

/// A spawner loads each prefab its instances reach once, however many spawners reach it, and
/// counts again once the world's assets or types change. It counts as many of the largest
/// instance as the most of its `most` and theirs, however long the chain, or each prefab at
/// the most of its spawners' `most`s where that's less.
#[test]
fn a_spawner_loads_each_prefab_it_reaches_once() {
    let (mut world, prefabs) = with_prefabs(&[
        ("leaf.prefab", spawning(&[])),
        ("middle.prefab", spawning(&[("leaf.prefab", 2); 3])),
        ("top.prefab", spawning(&[("middle.prefab", 2); 3])),
    ]);
    let [leaf, top] = [prefabs[0], prefabs[2]];
    let loaded = instances_loaded();
    let counted = world.spawned_bytes(top, 5);
    assert_eq!(instances_loaded() - loaded, 3, "each prefab once");
    let largest = world.instance_bytes(top);
    assert!(world.instance_bytes(leaf) < largest);
    assert_eq!(counted, 5 * largest, "five of the largest instance");
    assert_eq!(
        world.spawned_bytes(top, 1),
        2 * largest,
        "the most its spawns keep"
    );
    assert_eq!(instances_loaded() - loaded, 3, "counted already");
    world.register::<Belt>().expect("described");
    assert_eq!(world.spawned_bytes(top, 5), counted);
    assert_eq!(instances_loaded() - loaded, 6, "the types changed");
    world
        .assets_mut()
        .add_prefab("other".into(), "other".into(), None);
    assert_eq!(world.spawned_bytes(top, 5), counted);
    assert_eq!(instances_loaded() - loaded, 9, "the assets changed");
    // Each of 8 spawns the next, the last keeping 7 swarmers.
    let chain: Vec<(String, String)> = (0..8)
        .map(|n| {
            let next = format!("chain{}.prefab", n + 1);
            let spawns = match n {
                0..6 => vec![(next.as_str(), 2)],
                6 => vec![(next.as_str(), 7)],
                _ => Vec::new(),
            };
            (format!("chain{n}.prefab"), spawning(&spawns))
        })
        .collect();
    let (world, prefabs) = with_prefabs(&chain);
    let largest = world.instance_bytes(prefabs[0]);
    assert_eq!(world.spawned_bytes(prefabs[0], 1), 7 * largest);
    // A large boss whose spawner keeps 100 small minions, beside 20 that keep none.
    let mut boss = vec![("minion.prefab", 100)];
    boss.extend([("minion.prefab", 0); 20]);
    let (world, prefabs) = with_prefabs(&[
        ("boss.prefab", spawning(&boss)),
        ("minion.prefab", spawning(&[])),
    ]);
    let [boss, minion] = [0, 1].map(|at| world.instance_bytes(prefabs[at]));
    assert!(boss + 100 * minion < 100 * boss, "{boss} and {minion}");
    assert_eq!(world.spawned_bytes(prefabs[0], 1), boss + 100 * minion);
}

/// A prefab whose spawners spawn it again, through any others, counts as many of the largest
/// instance it reaches as the most its spawners keep, whichever is counted first: the world's
/// swarmers hold them all to it. A spawner keeping none counts nothing, and its prefab isn't
/// reached.
#[test]
fn a_prefab_that_spawns_itself_counts_the_most_its_spawners_keep() {
    let prefabs = [
        ("self.prefab", spawning(&[("self.prefab", 2)])),
        ("zero.prefab", spawning(&[("two.prefab", 0)])),
        ("two.prefab", spawning(&[("zero.prefab", 4)])),
        ("outer.prefab", spawning(&[("self.prefab", 0)])),
        ("apart.prefab", spawning(&[])),
    ];
    let (world, made) = with_prefabs(&prefabs);
    let first: Vec<u64> = (made.iter())
        .map(|&prefab| world.spawned_bytes(prefab, 3))
        .collect();
    let (world, made) = with_prefabs(&prefabs);
    let mut last: Vec<u64> = (made.iter().rev())
        .map(|&prefab| world.spawned_bytes(prefab, 3))
        .collect();
    last.reverse();
    assert_eq!(first, last, "alike whichever is counted first");
    let one = |at: usize| world.instance_bytes(made[at]);
    let expected = [
        3 * one(0),
        3 * one(1),
        4 * one(1).max(one(2)),
        3 * one(3),
        3 * one(4),
    ];
    assert_eq!(first, expected);
    assert_eq!(world.spawned_bytes(made[0], 1), 2 * one(0));
    assert_eq!(world.spawned_bytes(made[0], 0), 0, "a spawner keeping none");
}

/// A world holding a row that measures past any room measures past it, though another row of
/// its column measures little: a column's rows sum exactly.
#[test]
fn a_row_past_any_room_keeps_the_world_past_it() {
    let mut world = World::seeded(1);
    world.register::<BulletEmitter2D>().expect("described");
    world.spawn(BulletEmitter2D {
        count: u32::MAX,
        ticks: u32::MAX,
        ..BulletEmitter2D::default()
    });
    world.spawn(BulletEmitter2D::default());
    assert_eq!(world.measure(&mut Measured::default()), u64::MAX);
}

/// A type declared or registered since a measure leaves what it walked of the others, so a
/// mod's script that declares one doesn't make the next measure walk the world again. A type
/// declared again walks its rows afresh.
#[test]
fn a_measure_keeps_what_it_walked_of_types_that_stay() {
    let mut world = World::seeded(1);
    let mut kept = Measured::default();
    let text = |default: &str| {
        let default = Value::String(default.to_owned());
        vec![(Ident::Borrowed("s"), Kind::Text, default)]
    };
    let said = world.declare("Said", "", text("")).expect("declared");
    for _ in 0..64 {
        let note = world.spawn(Note {
            text: "n".repeat(100),
            marks: Vec::new(),
        });
        world.add_default(note, "Said").expect("added");
    }
    let fresh = |world: &World| world.measure(&mut Measured::default());
    world.measure(&mut kept);
    assert_eq!(kept.walked(), 128, "each row of each type that walks");
    world.declare("Other", "", text("x")).expect("declared");
    world.register::<Belt>().expect("registered");
    assert_eq!(world.measure(&mut kept), fresh(&world));
    assert_eq!(kept.walked(), 128, "new types walk no row again");
    world
        .redeclare(said, "", text("y"))
        .expect("declared again");
    assert_eq!(world.measure(&mut kept), fresh(&world));
    assert_eq!(kept.walked(), 192, "a type declared again walks its rows");
}

/// A sand grid measures the cells its size calls for before a step makes them, and alike after:
/// two bytes a cell and more. Cells read from text measure what their text said.
#[test]
fn a_sand_grid_measures_its_size_before_it_s_made() {
    let mut world = World::seeded(1);
    let mut kept = Measured::default();
    world.register::<Sand>().expect("described");
    let empty = world.measure(&mut kept);
    let grid = world.spawn(Sand {
        width: 4096,
        height: 4096,
        ..Sand::default()
    });
    let unmade = world.measure(&mut kept) - empty;
    assert!(unmade >= 2 << 24, "{unmade}");
    crate::sand::fill(&mut world);
    let cells = &world.get::<Sand>(grid).expect("a grid").cells;
    assert_eq!(cells.width(), 4096, "made");
    let text = cells.text();
    let counted = value_bytes(&world, cells);
    assert_eq!(world.measure(&mut kept) - empty, unmade, "alike once made");
    assert_eq!(
        SandCells::text_bytes(text.as_bytes()),
        counted,
        "a text counts what it makes"
    );
    assert_eq!(SandCells::text_bytes(b"not cells"), 16);
}

/// A measure kept between changes walks only the rows changed since, or whose entity did. So a
/// world of large strings costs a measure what a changed row costs, and a row taken out costs
/// the row that took its place.
#[test]
fn a_measure_walks_only_the_rows_changed_since() {
    let mut world = World::seeded(1);
    let mut kept = Measured::default();
    let notes: Vec<Entity> = (0..256)
        .map(|_| {
            world.spawn(Note {
                text: "n".repeat(1 << 16),
                marks: Vec::new(),
            })
        })
        .collect();
    let fresh = |world: &World| world.measure(&mut Measured::default());
    world.measure(&mut kept);
    assert_eq!(kept.walked(), 256, "a first measure walks each row");
    assert_eq!(world.measure(&mut kept), fresh(&world));
    assert_eq!(kept.walked(), 256, "an unchanged world walks none");
    world
        .get_mut::<Note>(notes[7])
        .expect("a note")
        .marks
        .push(1);
    assert_eq!(world.measure(&mut kept), fresh(&world));
    assert_eq!(kept.walked(), 257, "one row changed");
    world.despawn(notes[3]).expect("alive");
    assert_eq!(world.measure(&mut kept), fresh(&world));
    assert_eq!(
        kept.walked(),
        258,
        "the last row took the place of the one gone"
    );
}

/// A script's component that left its entity measures what it held while the world's `Gone`
/// keeps it for the script's `removed`: a field of 1 MiB still counts once its entity goes.
#[test]
fn what_scripts_components_leave_counts_until_taken() {
    let mut world = World::seeded(1);
    let text = vec![(
        Ident::Borrowed("s"),
        Kind::Text,
        Value::String(String::new()),
    )];
    let said = world.declare("Said", "", text).expect("declared");
    let entity = world.spawn(());
    world.add_default(entity, "Said").expect("added");
    let field = world.field_to_set(entity, said, 0, None).expect("a field");
    field
        .set_value(&Value::String("s".repeat(1 << 20)))
        .expect("set");
    world.start(entity, said);
    world.despawn(entity).expect("alive");
    let measured = world.measure(&mut Measured::default());
    assert!(measured >= 1 << 20, "{measured}");
}

/// Physics' bodies, colliders, characters and joints count what rapier keeps for each beside
/// their rows: a 2D body and its box at least 2 KiB, a 3D one's 4 KiB.
#[test]
fn physics_counts_what_rapier_keeps() {
    let measure = |dim3: bool| {
        let mut world = World::seeded(1);
        for _ in 0..100 {
            match dim3 {
                false => world.spawn((
                    crate::RigidBody2D::default(),
                    crate::BoxCollider2D::default(),
                )),
                true => world.spawn((
                    crate::RigidBody3D::default(),
                    crate::BoxCollider3D::default(),
                )),
            };
        }
        world.measure(&mut Measured::default())
    };
    assert!(measure(false) >= 100 * 2048, "{}", measure(false));
    assert!(measure(true) >= 100 * 4096, "{}", measure(true));
}

/// A row of 2 KiB.
#[derive(Clone, Component)]
struct Wide {
    cells: [u64; 256],
}

/// The world counts each table, empty or not, and a table gives back the room of rows it
/// lost where the tables' room is large: 40,000 rows of 2 KiB despawned leave a table of no
/// room within 16 ticks. A world of less room keeps it, so its tables allocate nothing.
#[test]
fn tables_count_and_give_back_their_room() {
    let room = |world: &World| -> usize {
        let memory = world.memory();
        let columns = memory.tables[0].columns.iter();
        columns.map(|(_, room, _)| room).sum()
    };
    let mut world = World::seeded(1);
    let wide = || Wide { cells: [0; 256] };
    let rows: Vec<Entity> = (0..40_000).map(|_| world.spawn(wide())).collect();
    world.spawn(Note {
        text: String::new(),
        marks: Vec::new(),
    });
    let full = world.measure(&mut Measured::default());
    for row in rows {
        world.despawn(row).expect("alive");
    }
    let emptied = world.measure(&mut Measured::default());
    assert!(emptied >= 2 * 256, "{emptied}: two tables");
    assert!(emptied < full / 1000, "{emptied} of {full}");
    for _ in 0..16 {
        world.begin_tick();
    }
    assert_eq!(room(&world), 0, "the room of 40,000 rows");
    let mut small = World::seeded(1);
    let rows: Vec<Entity> = (0..1_000).map(|_| small.spawn(wide())).collect();
    for row in rows {
        small.despawn(row).expect("alive");
    }
    for _ in 0..16 {
        small.begin_tick();
    }
    assert!(
        room(&small) >= 1_000 * 2048,
        "a world of 2 MiB keeps its room"
    );
}

/// A measure kept between changes counts what a fresh one does, through spawns, despawns,
/// writes, moves between tables, copies and rewinds.
#[test]
fn a_kept_measure_counts_what_a_fresh_one_does() {
    let mut world = World::seeded(1);
    let mut kept = Measured::default();
    let fresh = |world: &World| world.measure(&mut Measured::default());
    let notes: Vec<Entity> = (0..50)
        .map(|i| {
            world.spawn(Note {
                text: "n".repeat(i),
                marks: vec![0; i % 7],
            })
        })
        .collect();
    assert_eq!(world.measure(&mut kept), fresh(&world));
    let snapshot = world.clone();
    let mut state = 7u64;
    for step in 0..200 {
        let bits = crate::ecs::splitmix64(&mut state);
        let note = notes[(bits % notes.len() as u64) as usize];
        if !world.contains(note) {
            continue;
        }
        match (bits >> 8) % 5 {
            0 => world.get_mut::<Note>(note).expect("a note").text.push('x'),
            1 => {
                world.insert(note, Transform::IDENTITY).expect("alive");
            }
            2 => world.despawn(note).expect("alive"),
            3 => world.get_mut::<Note>(note).expect("a note").marks.clear(),
            _ => {
                world.spawn(Note {
                    text: "s".repeat(step),
                    marks: Vec::new(),
                });
            }
        }
        if step % 3 == 0 {
            assert_eq!(world.measure(&mut kept), fresh(&world), "step {step}");
        }
        if step == 100 {
            world.rewind(&snapshot);
            assert_eq!(world.measure(&mut kept), fresh(&world), "rewound");
        }
    }
    let copy = world.clone();
    assert_eq!(copy.measure(&mut kept), fresh(&world), "a copy");
    assert_eq!(world.measure(&mut kept), fresh(&world));
}
