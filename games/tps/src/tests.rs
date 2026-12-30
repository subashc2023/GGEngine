//! The game's tests.

use std::path::Path;

use gg_engine::math::libm;

use super::*;

/// The game's project's directory.
fn dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

/// A context with the game's start scene loaded, the layer and its ticks.
/// The game's `load` makes them this way.
fn loaded() -> (Context, Game, Ticks) {
    let mut cx = Context::seeded(1).root(dir());
    let mut game = Game::new();
    game.load(&mut cx).expect("loaded");
    let path = dir().join("scenes/main.ron");
    cx.load_scene_file(path).expect("the scene loads");
    let ticks = game.ticks().expect("it ticks");
    (cx, game, ticks)
}

/// Runs `count` of the game's ticks, on the input queued.
fn run(cx: &mut Context, game: &mut Ticks, count: u64) {
    for number in 0..count {
        cx.tick_with(game, Tick { number });
    }
}

/// Presses or lets go of `key`, as the window would.
fn key(cx: &mut Context, game: &mut Game, key: Key, pressed: bool) {
    let event = Event::Key {
        key,
        pressed,
        repeat: false,
    };
    let _ = game.event(cx, &event);
}

/// Presses `key` and lets go of it before the next tick.
fn tap(cx: &mut Context, game: &mut Game, tapped: Key) {
    key(cx, game, tapped, true);
    key(cx, game, tapped, false);
}

/// The player's place.
fn player(world: &World) -> (Entity, DVec3) {
    let (entity, at, _) = world
        .query::<(Entity, &Transform, &Player)>()
        .next()
        .expect("a player");
    (entity, at.translation)
}

/// The start scene loads, and saves to its own bytes.
#[test]
fn the_scene_loads_and_saves_as_it_is() {
    Context::assert_start_scene_saves(dir(), &mut Game::new());
}

/// A dodge rolls the player along its walk at `roll_speed`.
/// Another dodge before `roll_cooldown` is up does nothing. Once it's up, a dodge rolls again.
#[test]
fn a_dodge_rolls_and_waits_out_its_cooldown() {
    let (mut cx, mut game, mut ticks) = loaded();
    // Lands on the floor first, then walks right.
    run(&mut cx, &mut ticks, 64);
    key(&mut cx, &mut game, Key::KeyD, true);
    tap(&mut cx, &mut game, Key::ControlLeft);
    run(&mut cx, &mut ticks, 1);
    let (entity, _) = player(cx.world());
    let rolled = |cx: &Context| *cx.world().get::<Player>(entity).expect("a player");
    let rolling = rolled(&cx);
    assert!(
        rolling.rolling > 0.0 && rolling.roll_way.x > 0.99,
        "{:?}",
        rolling.roll_way
    );
    let velocity = cx
        .world()
        .get::<CharacterController3D>(entity)
        .expect("one")
        .velocity;
    assert!((velocity.x - rolling.roll_speed).abs() < 1e-4, "{velocity}");
    // A dodge on the last tick of the cooldown must not start a roll when it expires.
    let count = |seconds: f32| (seconds / Tick::SECONDS).ceil() as u64;
    let duration = count(rolling.roll_time);
    let cooldown = count(rolling.roll_cooldown);
    run(&mut cx, &mut ticks, duration);
    assert_eq!(rolled(&cx).rolling, 0.0);
    run(&mut cx, &mut ticks, cooldown - duration - 2);
    tap(&mut cx, &mut game, Key::ControlLeft);
    for _ in 0..2 {
        run(&mut cx, &mut ticks, 1);
        assert_eq!(rolled(&cx).rolling, 0.0);
    }
    assert_eq!(rolled(&cx).cooldown, 0.0);
    tap(&mut cx, &mut game, Key::ControlLeft);
    run(&mut cx, &mut ticks, 1);
    assert!(rolled(&cx).rolling > 0.0);
}

/// Forward walks the player away from the camera, a jump lifts it, and the camera follows.
#[test]
fn the_player_walks_forward_jumps_and_the_camera_follows() {
    let (mut cx, mut game, mut ticks) = loaded();
    // Lands on the floor first, then walks forward for a second.
    run(&mut cx, &mut ticks, 64);
    let (entity, start) = player(cx.world());
    key(&mut cx, &mut game, Key::KeyW, true);
    run(&mut cx, &mut ticks, 64);
    let walked = player(cx.world()).1;
    assert!(
        walked.z < start.z - 5.0 && walked.x.abs() < 0.01,
        "{walked}"
    );
    key(&mut cx, &mut game, Key::KeyW, false);
    tap(&mut cx, &mut game, Key::Space);
    run(&mut cx, &mut ticks, 8);
    let jumping = player(cx.world()).1;
    assert!(jumping.y > walked.y + 0.5, "{jumping}");
    let grounded = |world: &World| {
        world
            .get::<CharacterController3D>(entity)
            .map(|c| c.grounded)
    };
    assert_eq!(grounded(cx.world()), Some(false));
    let (_, camera, _) = view(cx.world()).expect("a camera");
    let behind = (camera - jumping).length();
    assert!((2.0..8.0).contains(&behind), "{behind}");
}

/// The mouse turns the rig, and a shot from its middle removes the target it hits and scores.
#[test]
fn a_shot_removes_the_target_it_hits() {
    let (mut cx, _, mut ticks) = loaded();
    run(&mut cx, &mut ticks, 4);
    let targets = |world: &World| world.query::<&Target>().count();
    assert_eq!(targets(cx.world()), 5);
    // Aimed at the sky, nothing is hit.
    apply(
        cx.world_mut(),
        &Command::Look {
            by: Vec2::new(0.0, -400.0),
        },
        None,
    );
    run(&mut cx, &mut ticks, 2);
    let (_, _, forward) = view(cx.world()).expect("a camera");
    assert!(forward.y > 0.0, "looking up: {forward}");
    apply(cx.world_mut(), &Command::Fire, None);
    assert_eq!(targets(cx.world()), 5);
    // Aim at the red target from where the camera is, as the rig turns toward it.
    let (aimed, at) = {
        let world = cx.world();
        let (entity, at, _) = (world.query::<(Entity, &Transform, &Target)>())
            .find(|(_, _, target)| target.points == 3)
            .expect("the red target");
        (entity, at.translation)
    };
    for rig in cx.world_mut().query_mut::<&mut Rig>() {
        rig.shoulder = 0.0;
        rig.aim_shoulder = 0.0;
    }
    for _ in 0..4 {
        let (_, from, _) = view(cx.world()).expect("a camera");
        let way = (at - from).as_vec3().normalize();
        for look in cx.world_mut().query_mut::<&mut Look>() {
            look.yaw = libm::atan2f(-way.x, -way.z).rem_euclid(TAU);
            look.pitch = libm::asinf(way.y);
        }
        run(&mut cx, &mut ticks, 1);
    }
    apply(cx.world_mut(), &Command::Fire, None);
    // Knocked, not gone: it tumbles, and goes after TOPPLE seconds.
    assert_eq!(targets(cx.world()), 5);
    let fallen = *cx.world().get::<Target>(aimed).expect("it still tumbles");
    assert!(fallen.fall > 0.0);
    let body = *cx.world().get::<RigidBody3D>(aimed).expect("a body");
    assert_eq!(body.body_type, BodyType::Dynamic);
    // A second shot at it scores nothing more.
    apply(cx.world_mut(), &Command::Fire, None);
    assert_eq!(
        cx.world().query::<&Score>().next().expect("a score").hits,
        1
    );
    let tumble = (TOPPLE / Tick::SECONDS).ceil() as u64;
    run(&mut cx, &mut ticks, tumble - 1);
    assert!(cx.world().contains(aimed));
    run(&mut cx, &mut ticks, 1);
    assert!(!cx.world().contains(aimed));
    assert_eq!(targets(cx.world()), 4);
    let score = *cx.world().query::<&Score>().next().expect("a score");
    assert_eq!(score.hits, 1);
    assert_eq!(score.points, 3);
}

/// Every shot turns the player to face it, kicks and flashes the gun, and sends a round from it to
/// where the shot lands, whether that's the ground, a target or nothing. Only a target marks the
/// crosshair, and only what isn't one takes a mark, which goes in time.
#[test]
fn every_shot_shows_whatever_it_meets() {
    let (mut cx, _, mut ticks) = loaded();
    let count = |cx: &Context| {
        let world = cx.world();
        [
            world.query::<&Round>().count(),
            world.query::<&Mark>().count(),
        ]
    };
    let gun = |cx: &Context| *cx.world().query::<&Gun>().next().expect("a gun");
    run(&mut cx, &mut ticks, 64);
    // Where it looks, and whether it leaves a mark and hits a target.
    for (yaw, pitch, marks, hits) in [
        (2.0, 0.4, 0, false),
        (0.0, -0.2, 1, false),
        (0.0, 0.0, 1, true),
    ] {
        // Until the last shot's round got there, and its kick and marker went.
        run(&mut cx, &mut ticks, 128);
        assert_eq!(count(&cx)[0], 0);
        assert_eq!((gun(&cx).kick, gun(&cx).marker), (0.0, 0.0));
        for look in cx.world_mut().query_mut::<&mut Look>() {
            (look.yaw, look.pitch) = (yaw, pitch);
        }
        run(&mut cx, &mut ticks, 1);
        if hits {
            // A target where the crosshair is, 10 units past the camera.
            let (_, eye, forward) = view(cx.world()).expect("a camera");
            let target = cx
                .world_mut()
                .query_mut::<(&Target, &mut Transform)>()
                .next();
            let at = eye + (forward * 14.0).as_dvec3();
            target.expect("a target").1.translation = at;
            run(&mut cx, &mut ticks, 1);
        }
        apply(cx.world_mut(), &Command::Fire, None);
        let aim = aimed(cx.world()).expect("it aims");
        assert_eq!(count(&cx), [1, marks], "at {pitch}");
        assert_eq!((gun(&cx).kick, gun(&cx).marker > 0.0), (1.0, hits));
        let world = cx.world();
        let at = world.get::<Transform>(aim.shooter).expect("placed");
        let flat = |way: Vec3| way.with_y(0.0).normalize();
        assert!(
            flat(at.forward()).dot(flat(aim.way)) > 0.999,
            "it faces its shot"
        );
        // Its way ends where the shot landed.
        let (round, streak) = (world.query::<(&Round, &Transform)>()).next().expect("one");
        let ahead = (round.left + ROUND_LENGTH / 2.0) * round.way;
        let end = streak.translation + ahead.as_dvec3();
        let landed = aim
            .hit
            .map_or(aim.from + (aim.way * RANGE).as_dvec3(), |hit| hit.point);
        assert!((end - landed).length() < 0.05, "{end}, not {landed}");
    }
    run(&mut cx, &mut ticks, (MARK / Tick::SECONDS).ceil() as u64);
    assert_eq!(count(&cx), [0, 0], "marks go");
}

/// A shot goes from the player to what the crosshair is on. So what stands between the camera and
/// the player doesn't take it, and cover right before the player does.
#[test]
fn a_shot_leaves_the_player_and_not_the_camera() {
    let (mut cx, _, mut ticks) = loaded();
    run(&mut cx, &mut ticks, 64);
    let fixed = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let hit = |cx: &Context| {
        let aim = aimed(cx.world()).expect("it aims");
        aim.hit.expect("the ground, at least").entity
    };
    let open = hit(&cx);
    // Two units ahead of the camera, across all it sees, and short of the player.
    let (_, eye, forward) = view(cx.world()).expect("a camera");
    let at = Transform::from_translation(eye + (forward * 2.0).as_dvec3());
    let behind = (at.with_scale(Vec3::new(0.5, 0.5, 0.1)), fixed);
    let behind = cx
        .world_mut()
        .spawn((behind.0, behind.1, BoxCollider3D::default()));
    run(&mut cx, &mut ticks, 2);
    assert_eq!(hit(&cx), open);
    cx.world_mut().despawn(behind).expect("alive");
    // Before the player, off to the left of what the camera's middle passes.
    let (_, at) = player(cx.world());
    let cover = Transform::from_translation(at + DVec3::new(0.0, 0.0, -1.0));
    let cover = cover.with_scale(Vec3::new(0.8, 2.0, 0.1));
    let cover = cx
        .world_mut()
        .spawn((cover, fixed, BoxCollider3D::default()));
    run(&mut cx, &mut ticks, 2);
    assert_eq!(hit(&cx), cover);
}

/// A click grabs the cursor without firing. Escape releases the cursor and cancels aim.
#[test]
fn a_click_grabs_the_cursor_and_escape_lets_go() {
    let (mut cx, mut game, mut ticks) = loaded();
    let click = Event::MouseButton {
        button: MouseButton::Left,
        pressed: true,
    };
    let _ = game.event(&mut cx, &click);
    game.update(&mut cx, Duration::from_millis(16));
    assert!(cx.cursor_grabbed());
    assert_eq!(game.commands.with_pending(std::mem::take), []);
    let _ = game.event(&mut cx, &click);
    assert_eq!(game.commands.with_pending(std::mem::take), [Command::Fire]);
    let aim = Event::MouseButton {
        button: MouseButton::Right,
        pressed: true,
    };
    let distance = |cx: &Context| {
        let (_, eye, _) = view(cx.world()).expect("a camera");
        (eye - player(cx.world()).1).length()
    };
    let _ = game.event(&mut cx, &aim);
    run(&mut cx, &mut ticks, 32);
    assert!(distance(&cx) < 3.0, "aim zooms in");
    key(&mut cx, &mut game, Key::Escape, true);
    game.update(&mut cx, Duration::from_millis(16));
    assert!(!cx.cursor_grabbed());
    run(&mut cx, &mut ticks, 32);
    assert!(distance(&cx) > 7.0, "Escape zooms back out");
}

/// The camera sits behind the player's shoulder, turned by its look, and a wall between them pulls
/// it in.
#[test]
fn the_camera_sits_behind_the_shoulder_and_walls_pull_it_in() {
    let (mut cx, _, mut ticks) = loaded();
    run(&mut cx, &mut ticks, 64);
    let (_, at) = player(cx.world());
    let camera = |cx: &Context| view(cx.world()).expect("a camera");
    let (_, eye, forward) = camera(&cx);
    let look = *cx.world().query::<&Look>().next().expect("a look");
    assert!(
        (forward - look.rotation() * Vec3::NEG_Z).length() < 1e-5,
        "{forward}"
    );
    let behind = eye - at;
    assert!((behind.x - 1.9).abs() < 0.01, "{behind}");
    assert!((behind.length() - 7.8).abs() < 0.5, "{behind}");
    // A wall a unit behind the player, across the camera's way.
    let wall = Transform::from_translation(at + DVec3::new(0.0, 0.7, 1.5))
        .with_scale(Vec3::new(8.0, 4.0, 0.2));
    let fixed = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    cx.world_mut()
        .spawn((wall, fixed, BoxCollider3D::default()));
    run(&mut cx, &mut ticks, 2);
    let (_, pulled, _) = camera(&cx);
    assert!((pulled - at).length() < 2.0, "pulled in: {pulled}");
}
