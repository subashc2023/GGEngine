use gg_core::math::Vec3;
use gg_renderer::{Mipmaps, Texture, Textures};
use gg_world::WorldInternal;
use gg_world::sheet::Described;

use super::*;
use crate::{WorldAnimation, step_animation};

/// A world with an entity that has a [`Gait`], and its child that shows a character of a sheet.
///
/// Each clip has 8 cells at 8 a second. A walk goes at 1 metre a second, a run at 4 and what flies at 2.
fn walker(clips: &[&str], directions: (u32, f32)) -> (World, Entity, Entity) {
    let mut textures = Textures::default();
    let texture = textures.add("sheet", [1, 1], &[0; 4], Mipmaps::None);
    let texture = texture.expect("a texture");
    let mut world = World::seeded(1);
    (world.assets_mut()).add_texture(texture, "a.png".into(), "a".into());
    bake(&mut world, texture, clips, directions);
    let entity = world.spawn((Transform::IDENTITY, Gait::default()));
    let shown = world.baked(texture, "ada").expect("a character");
    let child = world.spawn((shown.transform, shown.sprite, shown.flipbook, shown.clip));
    world.set_parent(child, Some(entity)).expect("alive");
    (world, entity, child)
}

/// Gives `texture` a sheet of the character's `clips`.
fn bake(world: &mut World, texture: Texture, clips: &[&str], directions: (u32, f32)) {
    let cells =
        SheetCells::from_parts([[256, 256], [32, 32]], (0, 8), (None, 1.0), [0.1, 0.0], &[]);
    let named = clips.iter().zip(0..).map(|(&clip, at)| {
        let names = ["ada", clip].map(String::from);
        let loops = !["jump", "fall", "land", "slash", "die", "roll", "dash"].contains(&clip);
        let speed = match clip {
            "walk" | "carry" => 1.0,
            "run" => 4.0,
            "fly" => 2.0,
            _ => 0.0,
        };
        (names, [at * 8 * directions.0, 8, 8], (8.0, loops, speed))
    });
    let described = Described {
        cells: cells.with_names(directions, named),
        normal: None,
        surface: None,
        packed: None,
    };
    world.assets_mut().set_sheet(texture, Some(described));
}

/// Moves `entity` at `velocity` metres a second for `ticks` ticks, stepping animation in each.
fn go(world: &mut World, entity: Entity, velocity: Vec2, ticks: u32) {
    for _ in 0..ticks {
        let gone = (velocity * Tick::SECONDS).extend(0.0).as_dvec3();
        (world.get_mut::<Transform>(entity).expect("placed")).translation += gone;
        step_animation(world);
    }
}

fn playing(world: &World, child: Entity) -> (&str, f32) {
    let clip = world.get::<SheetClip>(child).expect("a clip");
    let book = world.get::<Flipbook>(child).expect("a flipbook");
    (
        clip.name.split_once('/').map_or("", |(_, clip)| clip),
        book.rate,
    )
}

/// What can't walk flies, up and down too, as fast as it goes. What can does once it's told, and even as gravity
/// pulls it.
#[test]
fn what_flies_flies_as_fast_as_it_goes() {
    for (clips, told) in [
        (&["fly", "hover"][..], false),
        (&["idle", "walk", "jump", "fall", "fly", "hover"][..], true),
    ] {
        let (mut world, entity, child) = walker(clips, (1, 0.0));
        let body = CharacterController2D {
            gravity: if told { -9.8 } else { 0.0 },
            ..CharacterController2D::default()
        };
        world.insert(entity, body).expect("alive");
        world.get_mut::<Gait>(entity).expect("one").flies = told;
        for (velocity, clip, rate) in [
            (Vec2::ZERO, "hover", 8.0),
            (Vec2::X * 2.0, "fly", 8.0),
            (Vec2::new(-1.8, 2.4), "fly", 12.0),
            (Vec2::NEG_Y, "fly", 4.0),
            (Vec2::ZERO, "hover", 8.0),
        ] {
            go(&mut world, entity, velocity, 60);
            let (played, at) = playing(&world, child);
            assert_eq!(played, clip, "{clips:?} at {velocity} m/s");
            assert!((at - rate).abs() < 0.2, "{clip} at {at}, not {rate}");
        }
        let sprite = world.get::<Sprite>(child).expect("a sprite");
        assert!(baked::mirrored(sprite), "it went left last");
    }
    let (mut world, entity, child) = walker(&["idle", "walk", "fly", "hover"], (1, 0.0));
    go(&mut world, entity, Vec2::X, 60);
    assert_eq!(playing(&world, child).0, "walk", "it isn't told it flies");
}

/// It stands, walks and runs by how fast its entity goes, its clip as much faster as it goes than
/// the clip's own speed, and more for one drawn smaller.
#[test]
fn a_walk_plays_as_fast_as_its_entity_goes() {
    let (mut world, entity, child) = walker(&["idle", "walk", "run"], (1, -90.0));
    go(&mut world, entity, Vec2::ZERO, 2);
    assert_eq!(
        playing(&world, child),
        ("", 8.0),
        "it stands, as it was shown"
    );
    for (speed, clip, rate) in [(1.0, "walk", 8.0), (1.5, "walk", 12.0), (4.0, "run", 8.0)] {
        go(&mut world, entity, Vec2::X * speed, 60);
        let (played, at) = playing(&world, child);
        assert_eq!(played, clip, "at {speed} m/s");
        assert!(
            (at - rate).abs() < 0.2,
            "{clip} at {speed} m/s plays {at} a second"
        );
    }
    go(&mut world, entity, Vec2::ZERO, 30);
    assert_eq!(playing(&world, child), ("idle", 8.0));

    world.get_mut::<Transform>(entity).expect("placed").scale = Vec3::splat(0.8);
    go(&mut world, entity, Vec2::X, 60);
    let (played, at) = playing(&world, child);
    assert!(
        played == "walk" && (at - 10.0).abs() < 0.2,
        "{played} at {at}"
    );

    // Put elsewhere at once, it doesn't run there.
    go(&mut world, entity, Vec2::ZERO, 30);
    go(&mut world, entity, Vec2::X * 640.0, 1);
    assert_eq!(playing(&world, child).0, "idle");
}

/// It faces the nearest of its sheet's rows, which stays until it turns well past the middle, and
/// keeps it as it stands.
#[test]
fn it_faces_the_way_it_goes() {
    let (mut world, entity, child) = walker(&["idle", "walk"], (4, -90.0));
    let row = |world: &World| world.get::<SheetClip>(child).expect("a clip").direction;
    for (way, faces) in [
        (Vec2::NEG_Y, 0),
        (Vec2::X, 1),
        (Vec2::new(1.0, 1.05), 1),
        (Vec2::Y, 2),
        (Vec2::new(-1.0, 1.05), 2),
        (Vec2::NEG_X, 3),
        (Vec2::ZERO, 3),
        (Vec2::NEG_Y, 0),
    ] {
        go(&mut world, entity, way, 30);
        assert_eq!(row(&world), faces, "going {way}");
    }
}

/// In a world whose y is up, it faces the way it goes over the ground, and shows its back as it goes
/// into the scene.
#[test]
fn it_goes_over_a_3d_scenes_ground() {
    let (mut world, entity, child) = walker(&["idle", "walk"], (4, 0.0));
    world.get_mut::<Gait>(entity).expect("one").y_up = true;
    for (way, faces) in [
        (Vec3::NEG_Z, 1),
        (Vec3::NEG_X, 2),
        (Vec3::Z, 3),
        (Vec3::X, 0),
    ] {
        // Up a slope, too.
        let gone = (way * Tick::SECONDS).with_y(0.01).as_dvec3();
        for _ in 0..30 {
            world
                .get_mut::<Transform>(entity)
                .expect("placed")
                .translation += gone;
            step_animation(&mut world);
        }
        let clip = world.get::<SheetClip>(child).expect("a clip");
        assert_eq!(clip.direction, faces, "going {way}");
        let (played, rate) = playing(&world, child);
        assert!(
            played == "walk" && (rate - 8.0).abs() < 0.2,
            "{played} at {rate}"
        );
    }
}

/// A sheet of one direction is mirrored to go left, about its origin, and stays so as it stands or
/// goes up.
#[test]
fn a_sheet_of_one_direction_is_mirrored_to_go_left() {
    let (mut world, entity, child) = walker(&["idle", "walk"], (1, -60.0));
    let mirrored = |world: &World| baked::mirrored(world.get::<Sprite>(child).expect("a sprite"));
    let across = |world: &World| world.get::<Transform>(child).expect("placed").translation.x;
    for (way, left) in [
        (Vec2::X, false),
        (Vec2::NEG_X, true),
        (Vec2::ZERO, true),
        (Vec2::Y, true),
        (Vec2::X, false),
    ] {
        go(&mut world, entity, way, 30);
        assert_eq!(mirrored(&world), left, "going {way}");
        // Its origin is a tenth of its cell right of the middle, or left of it mirrored.
        let at = match left {
            true => 0.1,
            false => -0.1,
        };
        assert!(
            (across(&world) - at).abs() < 1e-6,
            "{} going {way}",
            across(&world)
        );
    }
}

/// A clip a game plays goes on to its end, one that loops until the game plays `idle`, and `die`
/// until the game plays another. One played once the last is over starts too, as does one that a
/// bake brings later.
#[test]
fn a_clip_a_game_plays_goes_on() {
    let clips = ["idle", "walk", "slash", "sit", "die"];
    let (mut world, entity, child) = walker(&clips, (1, 0.0));
    let play = |world: &mut World, name: &str| {
        world
            .get_mut::<SheetClip>(child)
            .expect("a clip")
            .play(name);
    };
    play(&mut world, "ada/slash");
    go(&mut world, entity, Vec2::X, 60);
    assert_eq!(playing(&world, child).0, "slash");
    go(&mut world, entity, Vec2::X, 10);
    assert_eq!(playing(&world, child).0, "walk", "once it's over");
    play(&mut world, "sit");
    go(&mut world, entity, Vec2::X, 200);
    assert_eq!(playing(&world, child).0, "", "it sits on, by its bare name");
    play(&mut world, "idle");
    go(&mut world, entity, Vec2::X, 1);
    assert_eq!(playing(&world, child).0, "walk");
    play(&mut world, "ada/die");
    go(&mut world, entity, Vec2::X, 200);
    assert_eq!(playing(&world, child).0, "die");
    play(&mut world, "ada/slash");
    go(&mut world, entity, Vec2::X, 60);
    assert_eq!(playing(&world, child).0, "slash", "after one that's over");
    play(&mut world, "ada/roll");
    go(&mut world, entity, Vec2::X, 60);
    let sheet = world.get::<Sprite>(child).expect("a sprite").texture;
    let baked = [&clips[..], &["roll"]].concat();
    bake(&mut world, sheet.expect("a sheet"), &baked, (1, 0.0));
    go(&mut world, entity, Vec2::X, 60);
    assert_eq!(playing(&world, child).0, "roll", "baked once slash is over");
    go(&mut world, entity, Vec2::X, 10);
    assert_eq!(playing(&world, child).0, "walk");
}

/// A character with gravity goes by what it means to do: it jumps, falls and lands, and stands
/// against a wall and on a lift.
#[test]
fn a_character_with_gravity_jumps_falls_and_lands() {
    let clips = ["idle", "walk", "jump", "fall", "land"];
    let (mut world, entity, child) = walker(&clips, (1, 0.0));
    let body = CharacterController2D::default();
    world.insert(entity, body).expect("alive");
    let mut goes = |velocity, moves, grounded, ticks| {
        let body = CharacterController2D {
            velocity,
            grounded,
            ..body
        };
        *world.get_mut(entity).expect("a character") = body;
        go(&mut world, entity, moves, ticks);
        playing(&world, child).0.to_owned()
    };
    let up = Vec2::new(0.0, 5.0);
    assert_eq!(goes(Vec2::X, Vec2::X, true, 30), "walk");
    assert_eq!(
        goes(Vec2::X, Vec2::ZERO, true, 30),
        "idle",
        "held by a wall"
    );
    assert_eq!(goes(Vec2::ZERO, Vec2::X, true, 30), "idle", "carried");
    assert_eq!(goes(up, up, false, 2), "jump");
    assert_eq!(goes(-up, -up, false, 5), "fall");
    assert_eq!(goes(Vec2::ZERO, Vec2::ZERO, true, 10), "land");
    assert_eq!(goes(Vec2::ZERO, Vec2::ZERO, true, 90), "idle");
    assert_eq!(goes(-up, -up, false, 2), "idle", "a bump isn't a fall");
}

/// A worker at its job plays the job's clip and faces it, until it's done or drops it. One the sheet
/// lacks, and a job without one, have it stand.
#[test]
fn a_worker_shows_what_its_job_does() {
    let clips = ["idle", "walk", "dig", "eat"];
    let (mut world, entity, child) = walker(&clips, (4, 0.0));
    let job = |at, touch| Job {
        at,
        touch,
        ..Job::default()
    };
    let clip = |name: &str, facing| JobClip {
        name: name.to_owned(),
        facing,
    };
    let rock = world.spawn((job([3, 1], true), clip("dig", Vec2::ZERO)));
    let seat = world.spawn((job([2, 1], false), clip("eat", Vec2::NEG_X)));
    let sauna = world.spawn((job([2, 1], false), clip("sweat", Vec2::ZERO)));
    let bare = world.spawn(job([2, 1], false));
    let worker = Worker {
        job: Some(rock),
        ..Worker::default()
    };
    let walks = Walker::on(None, [2, 1]);
    world.insert(entity, worker).expect("alive");
    world.insert(entity, walks).expect("alive");
    let faces = |world: &World| world.get::<SheetClip>(child).expect("a clip").direction;
    let works = |world: &mut World, job: Option<Entity>, arrived: bool| {
        world.get_mut::<Worker>(entity).expect("a worker").job = job;
        world.get_mut::<Walker>(entity).expect("a walker").arrived = arrived;
        step_animation(world);
    };

    // On its way, it walks.
    go(&mut world, entity, Vec2::NEG_Y, 20);
    assert_eq!((playing(&world, child).0, faces(&world)), ("walk", 3));
    works(&mut world, Some(rock), true);
    assert_eq!((playing(&world, child), faces(&world)), (("dig", 8.0), 0));
    let pace = world.get::<Gait>(entity).expect("a gait").pace;
    assert_eq!(pace, GaitPace::Work);
    // Done, though the job is gone.
    world.despawn(rock).expect("alive");
    works(&mut world, None, false);
    assert_eq!((playing(&world, child).0, faces(&world)), ("idle", 0));
    works(&mut world, Some(seat), true);
    assert_eq!((playing(&world, child).0, faces(&world)), ("eat", 2));
    for job in [sauna, bare] {
        works(&mut world, Some(job), true);
        assert_eq!((playing(&world, child).0, faces(&world)), ("idle", 2));
    }
    // What the game plays meanwhile goes on, and so does the work once that's over.
    works(&mut world, Some(seat), true);
    world.get_mut::<SheetClip>(child).expect("a clip").name = "ada/dig".to_owned();
    go(&mut world, entity, Vec2::ZERO, 5);
    assert_eq!(playing(&world, child).0, "dig");
    world.get_mut::<SheetClip>(child).expect("a clip").name = "ada/idle".to_owned();
    go(&mut world, entity, Vec2::ZERO, 2);
    assert_eq!(playing(&world, child).0, "eat");
}

/// A worker with a load carries it, at its walk's speed, and holds it as it stands. A haul's clip
/// shows at its drop alone. A sheet without those clips walks and stands.
#[test]
fn a_worker_carries_its_load() {
    let clips = ["idle", "walk", "carry", "hold", "build"];
    for (clips, [going, standing]) in [
        (&clips[..], ["carry", "hold"]),
        (&clips[..2], ["walk", "idle"]),
    ] {
        let (mut world, entity, child) = walker(clips, (1, 0.0));
        let drops = JobClip {
            name: "build".to_owned(),
            ..JobClip::default()
        };
        let job = world.spawn((Job::default(), Haul::default(), drops));
        let worker = Worker {
            job: Some(job),
            ..Worker::default()
        };
        let mut walks = Walker::on(None, [0, 0]);
        walks.arrived = true;
        world.insert(entity, worker).expect("alive");
        world.insert(entity, walks).expect("alive");
        go(&mut world, entity, Vec2::X, 20);
        go(&mut world, entity, Vec2::ZERO, 20);
        assert_eq!(playing(&world, child).0, "idle", "at its pick-up");
        world.get_mut::<Worker>(entity).expect("a worker").load = 3;
        world.get_mut::<Walker>(entity).expect("a walker").arrived = false;
        go(&mut world, entity, Vec2::X, 60);
        let (clip, rate) = playing(&world, child);
        assert_eq!((clip, (rate - 8.0).abs() < 0.2), (going, true), "{rate}");
        go(&mut world, entity, Vec2::ZERO, 20);
        assert_eq!(playing(&world, child).0, standing);
        world.get_mut::<Walker>(entity).expect("a walker").arrived = true;
        step_animation(&mut world);
        let drops = if clips.len() > 2 { "build" } else { "idle" };
        assert_eq!(playing(&world, child).0, drops);
    }
}
