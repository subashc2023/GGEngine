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

/// Puts the player where nothing of the level is near, and answers where it then stands.
fn in_the_open(cx: &mut Context, ticks: &mut Ticks) -> DVec3 {
    let (entity, _) = player(cx.world());
    let at = cx.world_mut().get_mut::<Transform>(entity);
    at.expect("placed").translation = DVec3::new(-20.0, 1.0, 20.0);
    run(cx, ticks, 64);
    player(cx.world()).1
}

/// Adds a block that holds still, `size` around `at`.
fn block(cx: &mut Context, at: DVec3, size: Vec3) -> Entity {
    let at = Transform::from_translation(at).with_scale(size);
    let body = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    cx.world_mut().spawn((at, body, BoxCollider3D::default()))
}

/// Moves the red target to `at`.
fn target(cx: &mut Context, at: DVec3) -> Entity {
    let mut targets = cx
        .world_mut()
        .query_mut::<(Entity, &Target, &mut Transform)>();
    let (entity, _, place) = targets
        .find(|(_, target, _)| target.points == 3)
        .expect("red");
    place.translation = at;
    entity
}

/// Turns the camera until its middle is on `at`, as it moves with its look.
fn look_at(cx: &mut Context, ticks: &mut Ticks, at: DVec3) {
    for _ in 0..8 {
        let (_, eye, _) = view(cx.world()).expect("a camera");
        let way = (at - eye).as_vec3().normalize();
        for look in cx.world_mut().query_mut::<&mut Look>() {
            look.yaw = libm::atan2f(-way.x, -way.z).rem_euclid(TAU);
            look.pitch = libm::asinf(way.y);
        }
        run(cx, ticks, 1);
    }
}

/// Sets the rig as `set` does, and runs until it got there.
fn rig(cx: &mut Context, ticks: &mut Ticks, set: impl Fn(&mut Rig)) {
    cx.world_mut().query_mut::<&mut Rig>().for_each(set);
    run(cx, ticks, 128);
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
    assert!((2.0..5.0).contains(&behind), "{behind}");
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
    look_at(&mut cx, &mut ticks, at);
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
            flat(at.forward()).dot(flat((aim.to - at.translation).as_vec3())) > 0.999,
            "it faces its shot"
        );
        // Its way ends where the shot landed.
        let (round, streak) = (world.query::<(&Round, &Transform)>()).next().expect("one");
        let ahead = (round.left + ROUND_LENGTH / 2.0) * round.way;
        let end = streak.translation + ahead.as_dvec3();
        assert!((end - aim.to).length() < 0.05, "{end}, not {}", aim.to);
        assert!(aim.hit.is_none_or(|hit| hit.point == aim.to));
    }
    run(&mut cx, &mut ticks, (MARK / Tick::SECONDS).ceil() as u64);
    assert_eq!(count(&cx), [0, 0], "marks go");
}

/// A shot hits what the crosshair is on, though a crate stands between the gun and there, from the
/// hip and aiming, over either shoulder and over the head. What's between the camera and the player
/// doesn't take it either.
#[test]
fn the_crosshair_decides_what_a_shot_hits() {
    let (mut cx, _, mut ticks) = loaded();
    let at = in_the_open(&mut cx, &mut ticks);
    // The player is before the crate, and the target behind it: past its side for a shoulder, and
    // over its top for the head.
    for (over, aiming, side, tall) in [
        (View::Right, false, 1.0, 2.4),
        (View::Right, true, 1.0, 2.4),
        (View::Left, false, -1.0, 2.4),
        (View::Left, true, -1.0, 2.4),
        (View::Center, false, 1.0, 1.6),
        (View::Center, true, 1.0, 1.6),
    ] {
        let what = format!("{over:?}, aiming: {aiming}");
        rig(&mut cx, &mut ticks, |rig| {
            (rig.view, rig.aiming) = (over, aiming);
        });
        let red = at + DVec3::new(2.9 * side, 0.0, -6.0);
        let crate_at = at + DVec3::new(0.5 * side, f64::from(tall) / 2.0 - 0.9, -2.4);
        let cover = block(&mut cx, crate_at, Vec3::new(1.2, tall, 1.2));
        let red = (target(&mut cx, red), red);
        look_at(&mut cx, &mut ticks, red.1);
        let (_, eye, forward) = view(cx.world()).expect("a camera");
        let back = eye + (forward * 0.6).as_dvec3();
        let behind = block(&mut cx, back, Vec3::new(0.3, 0.3, 0.1));
        run(&mut cx, &mut ticks, 1);
        let aim = aimed(cx.world()).expect("it aims");
        assert_eq!(aim.hit.map(|hit| hit.entity), Some(red.0), "{what}");
        assert_eq!(aim.sight(cx.world()), Sight::Target, "{what}");
        // The crate is in the player's own way there.
        let way = (red.1 - at).as_vec3();
        let straight = cx
            .world()
            .cast_ray(Ray::new(at, way).excluding(aim.shooter));
        assert_eq!(straight.map(|hit| hit.entity), Some(cover), "{what}");
        for added in [cover, behind] {
            cx.world_mut().despawn(added).expect("alive");
        }
    }
}

/// A wall the barrel is in takes the shot, and the crosshair shows it, except where the crosshair is
/// on that wall too. A wall beside the gun takes nothing.
#[test]
fn only_a_barrel_in_a_wall_is_blocked() {
    let (mut cx, _, mut ticks) = loaded();
    let at = in_the_open(&mut cx, &mut ticks);
    let red = target(&mut cx, at + DVec3::new(0.8, 0.7, -9.0));
    let sight = |cx: &Context| {
        let aim = aimed(cx.world()).expect("it aims");
        (aim.sight(cx.world()), aim.hit.expect("a hit").entity)
    };
    look_at(&mut cx, &mut ticks, at + DVec3::new(0.8, 0.7, -9.0));
    assert_eq!(sight(&cx), (Sight::Target, red));
    // Right before the player, up to between the gun and the camera's line.
    let wall = block(
        &mut cx,
        at + DVec3::new(-0.3, 0.5, -0.8),
        Vec3::new(2.0, 3.0, 0.4),
    );
    run(&mut cx, &mut ticks, 1);
    assert_eq!(sight(&cx), (Sight::Blocked, wall));
    apply(cx.world_mut(), &Command::Fire, None);
    let score = cx.world().query::<&Score>().next().expect("a score").hits;
    assert_eq!((score, cx.world().query::<&Mark>().count()), (0, 1));
    // Wide enough that the crosshair is on it as well.
    cx.world_mut()
        .get_mut::<Transform>(wall)
        .expect("placed")
        .scale
        .x = 6.0;
    run(&mut cx, &mut ticks, 1);
    assert_eq!(sight(&cx), (Sight::Clear, wall));
    cx.world_mut().despawn(wall).expect("alive");
    // Along the player's right, with the gun in it.
    block(
        &mut cx,
        at + DVec3::new(0.95, 0.5, 0.0),
        Vec3::new(1.0, 3.0, 8.0),
    );
    look_at(&mut cx, &mut ticks, at + DVec3::new(0.0, 0.7, -9.0));
    target(&mut cx, at + DVec3::new(0.0, 0.7, -9.0));
    run(&mut cx, &mut ticks, 1);
    assert_eq!(sight(&cx), (Sight::Target, red));
}

/// A shot that passes a target closely hits it, and so does one past a target right before the
/// player. What the crosshair is on goes first, and a wall before the target still takes the shot.
#[test]
fn near_misses_and_targets_right_ahead_are_hit() {
    let (mut cx, _, mut ticks) = loaded();
    let at = in_the_open(&mut cx, &mut ticks);
    for look in cx.world_mut().query_mut::<&mut Look>() {
        (look.yaw, look.pitch) = (0.0, 0.0);
    }
    run(&mut cx, &mut ticks, 1);
    let (_, eye, _) = view(cx.world()).expect("a camera");
    let sight = |cx: &Context| aimed(cx.world()).expect("it aims").sight(cx.world());
    // The red target's radius, and how far its side is from the crosshair's line.
    let scene = target(&mut cx, at);
    let scale = cx.world().get::<Transform>(scene).expect("placed").scale;
    let radius = 0.5 * scale.max_element();
    for (off, hits) in [(-0.05, true), (0.1, true), (0.2, false)] {
        let away = DVec3::new(f64::from(radius + off), 0.0, -14.0);
        target(&mut cx, eye + away);
        run(&mut cx, &mut ticks, 1);
        assert_eq!(sight(&cx) == Sight::Target, hits, "{off} off");
    }
    // Straight before the player, left of the crosshair's line, near and further off.
    for (ahead, hits) in [(2.0, true), (5.0, false)] {
        target(&mut cx, at + DVec3::new(-0.2, 0.0, -ahead));
        run(&mut cx, &mut ticks, 1);
        assert_eq!(sight(&cx) == Sight::Target, hits, "{ahead} ahead");
    }
    target(&mut cx, at + DVec3::new(-0.2, 0.0, -2.0));
    block(
        &mut cx,
        at + DVec3::new(-0.35, 0.0, -1.2),
        Vec3::new(1.7, 3.0, 0.1),
    );
    run(&mut cx, &mut ticks, 1);
    assert_eq!(sight(&cx), Sight::Clear, "behind a wall");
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
    assert!(distance(&cx) > 3.5, "Escape zooms back out");
}

/// The mouse's button aims, however long it's down, and let go without a shot leaves it aiming until
/// the next press. So a touchpad, which can't shoot with it down, shoots aimed once it's let go.
/// Let go after a shot, it stops, as a mouse that holds it to shoot expects. A pad's trigger always
/// does.
#[test]
fn letting_go_of_the_aim_without_a_shot_leaves_it_aiming() {
    let (mut cx, mut game, mut ticks) = loaded();
    let mouse = |button, pressed| Event::MouseButton { button, pressed };
    let aim = |pressed| mouse(MouseButton::Right, pressed);
    let shoot = |pressed| mouse(MouseButton::Left, pressed);
    let trigger = |pressed| Event::PadButton {
        pad: gg_engine::Pad(0),
        button: PadButton::LeftTrigger,
        pressed,
    };
    let look = Event::MouseMotion { x: 40.0, y: 5.0 };
    let escape = Event::Key {
        key: Key::Escape,
        pressed: true,
        repeat: false,
    };
    // Grabs the cursor.
    let _ = game.event(&mut cx, &shoot(true));
    let _ = game.event(&mut cx, &shoot(false));
    // Each event, the ticks run after it, and whether it then aims.
    let steps = [
        ("a touchpad's press", aim(true), 128, true),
        ("looking with it down", look, 64, true),
        ("lifting", aim(false), 64, true),
        ("a shot", shoot(true), 4, true),
        ("a shot", shoot(false), 64, true),
        ("looking", look, 64, true),
        ("another shot", shoot(true), 4, true),
        ("another shot", shoot(false), 64, true),
        ("the next press", aim(true), 64, false),
        ("the next press", aim(false), 1, false),
        ("a tap within a tick", aim(true), 0, false),
        ("a tap within a tick", aim(false), 1, true),
        ("the next tap", aim(true), 0, true),
        ("the next tap", aim(false), 1, false),
        ("a mouse's hold", aim(true), 64, true),
        ("a shot in it", shoot(true), 4, true),
        ("a shot in it", shoot(false), 64, true),
        ("letting go", aim(false), 1, false),
        ("a trigger", trigger(true), 64, true),
        ("a trigger", trigger(false), 1, false),
        ("a press", aim(true), 1, true),
        ("a press", aim(false), 1, true),
        ("Escape", escape, 1, false),
    ];
    for (step, (what, event, count, aims)) in steps.into_iter().enumerate() {
        let _ = game.event(&mut cx, &event);
        run(&mut cx, &mut ticks, count);
        let rig = cx.world().query::<&Rig>().next().expect("a rig");
        assert_eq!(rig.aiming, aims, "step {step}, {what}");
    }
}

/// The camera sits behind the player's shoulder, turned by its look. The button takes it over the
/// head, then over the left shoulder with the gun in the left hand, and back.
#[test]
fn the_camera_goes_from_shoulder_to_head_to_shoulder() {
    let (mut cx, mut game, mut ticks) = loaded();
    run(&mut cx, &mut ticks, 64);
    let look = *cx.world().query::<&Look>().next().expect("a look");
    for (over, side, hand) in [
        (View::Right, 0.8, 0.56),
        (View::Center, 0.0, 0.56),
        (View::Left, -0.8, -0.56),
        (View::Right, 0.8, 0.56),
    ] {
        let world = cx.world();
        let now = world.query::<&Rig>().next().expect("a rig").view;
        assert_eq!(now, over);
        let (_, eye, forward) = view(world).expect("a camera");
        let ahead = look.rotation() * Vec3::NEG_Z;
        assert!((forward - ahead).length() < 1e-5, "{forward}");
        let behind = eye - player(world).1;
        assert!((behind.x - side).abs() < 0.01, "{over:?}: {behind}");
        assert!((behind.length() - 4.3).abs() < 0.3, "{over:?}: {behind}");
        let (_, gun) = world.query::<(&Gun, &Transform)>().next().expect("a gun");
        assert!((gun.translation.x - hand).abs() < 0.01, "{over:?}");
        tap(&mut cx, &mut game, Key::KeyH);
        run(&mut cx, &mut ticks, 128);
    }
}

/// The player never covers what the crosshair is on: in each view and on the way to the next, looking
/// up or down, from the hip or aiming, with a wall behind that pulls the camera in, or one on either
/// side that leaves it no room there.
#[test]
fn the_player_never_covers_the_crosshair() {
    let (mut cx, mut game, mut ticks) = loaded();
    let at = in_the_open(&mut cx, &mut ticks);
    let walls = [
        None,
        Some((DVec3::new(0.0, 0.0, 0.7), Vec3::new(8.0, 9.0, 0.4))),
        Some((DVec3::new(0.7, 0.0, 0.0), Vec3::new(0.4, 9.0, 20.0))),
        Some((DVec3::new(-0.7, 0.0, 0.0), Vec3::new(0.4, 9.0, 20.0))),
    ];
    for wall in walls {
        let added = wall.map(|(off, size)| block(&mut cx, at + off, size));
        for (aiming, pitch) in [(false, -1.2), (false, 0.0), (true, -0.6), (true, 0.5)] {
            for look in cx.world_mut().query_mut::<&mut Look>() {
                look.pitch = pitch;
            }
            rig(&mut cx, &mut ticks, |rig| rig.aiming = aiming);
            for tick in 0..3 * 48 {
                if tick % 48 == 0 {
                    tap(&mut cx, &mut game, Key::KeyH);
                }
                run(&mut cx, &mut ticks, 1);
                let (_, eye, forward) = view(cx.world()).expect("a camera");
                let body = player(cx.world()).1;
                // The body is what's within 0.4 of its axis, 0.5 up and down from its middle.
                let near = (0..=20).map(|i| {
                    let axis = body + DVec3::Y * (f64::from(i) / 20.0 - 0.5);
                    let to = (axis - eye).as_vec3();
                    to.reject_from_normalized(forward).length()
                });
                let near = near.fold(f32::INFINITY, f32::min);
                assert!(near > 0.41, "{near}: {wall:?}, {aiming}, {pitch}, {tick}");
                // Each wall's face is half a unit from the player.
                let into = wall.map_or(0.0, |(off, _)| (eye - body).dot(off.normalize()));
                assert!(into < 0.5, "{into}: {wall:?}, {aiming}, {pitch}, {tick}");
                // Only the one behind pulls it in.
                let behind = (body - eye).as_vec3().dot(forward);
                let least = if aiming { 1.0 } else { 3.0 };
                let pulled = wall.is_some_and(|(off, _)| off.z > 0.0);
                assert!(
                    pulled || behind > least,
                    "{behind}: {wall:?}, {aiming}, {pitch}"
                );
            }
        }
        if let Some(added) = added {
            cx.world_mut().despawn(added).expect("alive");
        }
    }
}
