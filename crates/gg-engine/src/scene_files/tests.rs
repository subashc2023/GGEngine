use std::fs::{self, File};
use std::time::{Duration, Instant, SystemTime};

use gg_core::math::{DVec3, Vec3};

use super::*;
use crate::args::Net;
use crate::cells::CellState;
use crate::cells::tests::{id_of, look_at, scene as cells_scene, xs};
use crate::dirs::tests::Scratch;
use crate::ecs::Operation;
use crate::edits::{Authors, Edit};
use crate::hot_reload::HotReload;
use crate::layer::{Offered, Stack};
use crate::net::{DELAY, Lockstep};
use crate::reflect::Value;
use crate::snapshot::{self, Run, Snapshot};
use crate::{Context, Entity, ModelNode, ModelRoot, Reflect, Tick, Transform, World};

/// Writes `text` at `path`, stamped `later` seconds past now, so a look sees it changed at any
/// grain of the clock.
pub(crate) fn save(path: &Path, text: &str, later: u64) {
    fs::write(path, text).expect("written");
    let at = SystemTime::now() + Duration::from_secs(later);
    let file = File::options().write(true).open(path).expect("opened");
    file.set_modified(at).expect("stamped");
}

pub(crate) use super::look_now;

/// Writes a project's manifest in `dir`.
///
/// The game's start scene `scenes/main.ron` holds `count` entities with transforms, saved from a
/// world of their own. Returns that world and the entities' IDs.
pub(crate) fn project(dir: &Path, count: usize) -> (World, Vec<EntityId>) {
    fs::create_dir_all(dir.join("scenes")).expect("a directory");
    let project = gg_api::Project {
        game: "tested".to_owned(),
        identifier: None,
        assets: ".".to_owned(),
        scenes: vec!["scenes".to_owned()],
        start: "scenes/main.ron".to_owned(),
        theme: None,
        fallback_fonts: Vec::new(),
        relay: None,
        icon: None,
        textures: Vec::new(),
    };
    fs::write(dir.join(gg_api::Project::FILE), project.text()).expect("written");
    let mut file = World::seeded(1);
    let roots: Vec<Entity> = (0..count)
        .map(|_| file.spawn(Transform::IDENTITY))
        .collect();
    let text = file.save_scene(&roots).expect("saved");
    save(&dir.join("scenes").join("main.ron"), &text, 0);
    let ids = roots.iter().map(|&root| file.id(root).expect("alive"));
    let ids = ids.collect();
    (file, ids)
}

/// A context of the project in `dir`, its start scene loaded as a layer's attach does.
pub(crate) fn started(dir: &Path) -> Context {
    let mut cx = Context::seeded(2).project(dir).expect("the project reads");
    cx.load_start_scene().expect("loaded");
    cx
}

pub(crate) fn create() -> Operation {
    Operation::Create {
        entity: None,
        parent: None,
        components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
    }
}

pub(crate) fn set_x(id: EntityId, x: f32) -> Operation {
    Operation::Set {
        entity: id,
        component: "Transform".into(),
        path: "translation.x".to_owned(),
        value: Value::F64(f64::from(x)),
    }
}

/// Applies `edit`, a client's, now through `stack`, as the tool API does. Returns what it did.
fn client(cx: &mut Context, stack: &mut Stack, edit: Edit) -> Done {
    match stack.offer(cx, edit, false) {
        Offered::Now(done) => done.unwrap_or_else(|error| panic!("{error:#}")),
        Offered::Later(_) => panic!("applied now, outside a lockstep session"),
    }
}

/// Applies `operations` as client `author`'s edit ([`client`]). Returns the IDs it made.
fn apply(
    cx: &mut Context,
    stack: &mut Stack,
    author: &str,
    operations: Vec<Operation>,
) -> Vec<EntityId> {
    let author = author.to_owned();
    match client(cx, stack, Edit::Apply { author, operations }) {
        Done::Applied(made) => made,
        Done::Stepped(_) => panic!("an apply applies"),
    }
}

fn owned_ids(cx: &Context) -> Vec<EntityId> {
    let owned = open_scene::owned(cx.world(), &cx.scene.scenes.files, &cx.scene.scenes.open);
    owned
        .iter()
        .map(|&entity| cx.world().id(entity).expect("alive"))
        .collect()
}

fn x(world: &World, id: EntityId) -> f64 {
    let entity = world.entity(id).expect("alive");
    world
        .get::<Transform>(entity)
        .expect("a transform")
        .translation
        .x
}

fn load_transforms(text: &str) -> World {
    let mut world = World::seeded(5);
    world.register::<Transform>().expect("registered");
    world.load_scene(text).expect("loaded");
    world
}

fn authors(cx: &Context) -> Vec<String> {
    let logs = cx.scene.authors.logs(cx.world());
    logs.map(|(author, _)| author.to_owned()).collect()
}

fn sorted(mut ids: Vec<EntityId>) -> Vec<EntityId> {
    ids.sort_unstable();
    ids
}

/// A project's start scene loads as a watched scene file and is the open scene.
///
/// Its edits' author is its path from the asset root. A game that isn't a project's has no open
/// scene.
#[test]
fn the_start_scene_loads_as_a_scene_file_of_its_project() {
    let dir = Scratch::new("start-scene");
    fs::create_dir_all(dir.0.join("scenes")).expect("a directory");
    let project = gg_api::Project {
        game: "tested".to_owned(),
        identifier: None,
        assets: ".".to_owned(),
        scenes: vec!["scenes".to_owned()],
        start: "scenes/main.ron".to_owned(),
        theme: None,
        fallback_fonts: Vec::new(),
        relay: None,
        icon: None,
        textures: Vec::new(),
    };
    fs::write(dir.0.join(gg_api::Project::FILE), project.text()).expect("written");
    let mut file = crate::World::seeded(1);
    let a = file.spawn(Transform::IDENTITY);
    let path = dir.0.join("scenes").join("main.ron");
    fs::write(&path, file.save_scene(&[a]).expect("saved")).expect("written");
    let mut cx = Context::seeded(2)
        .project(&dir.0)
        .expect("the project reads");
    assert_eq!(cx.project.root.as_deref(), Some(dir.0.as_path()));
    assert_eq!(cx.load_start_scene().expect("loaded").len(), 1);
    let files = &cx.scene.scenes.files;
    assert_eq!(files.len(), 1);
    assert_eq!(
        (&files[0].path, files[0].author.as_str()),
        (&path, "scenes/main.ron")
    );
    let open = cx.scene.scenes.open.author.as_deref();
    assert_eq!(open, Some("scenes/main.ron"));
    let none = Context::seeded(3).load_start_scene().err();
    assert_eq!(
        none.map(|error| error.code().as_str()),
        Some("engine.no_project")
    );
}

/// A saved scene file applies as an edit of its own, which an undo of its author takes back.
///
/// A file that doesn't load changes nothing. The next save is compared with the file as last
/// applied.
#[test]
fn a_scene_file_saved_applies_as_an_edit_of_its_own() {
    let dir = Scratch::new("scene-files");
    fs::create_dir_all(dir.0.join("scenes")).expect("a directory");
    let path = dir.0.join("scenes").join("level.ron");
    let mut file = crate::World::seeded(1);
    let a = file.spawn(Transform::IDENTITY);
    let old = file.save_scene(&[a]).expect("saved");
    save(&path, &old, 0);
    let mut cx = Context::seeded(2).root(&dir.0);
    let roots = cx.load_scene_file(&path).expect("loaded");
    assert_eq!(roots.len(), 1);
    let mut stack = Stack::default();
    // A first look sees it as loaded, applying nothing.
    look_now(&mut cx, &mut stack);
    assert_eq!(cx.scene.authors.logs(cx.world()).count(), 0);
    assert!(cx.dev.reload.is_none());
    let moved = Transform {
        translation: DVec3::new(1.0, 2.0, 3.0),
        ..Transform::IDENTITY
    };
    file.insert(a, moved).expect("alive");
    let new = file.save_scene(&[a]).expect("saved");
    save(&path, &new, 2);
    look_now(&mut cx, &mut stack);
    let at = |cx: &Context| *cx.world().get::<Transform>(roots[0]).expect("one");
    assert_eq!(at(&cx), moved);
    let logs: Vec<&str> = cx
        .scene
        .authors
        .logs(cx.world())
        .map(|(author, _)| author)
        .collect();
    assert_eq!(logs, ["scenes/level.ron"]);
    assert_eq!(&*cx.scene.scenes.files[0].text, new);
    assert_eq!((cx.dev.counts.edits, cx.dev.counts.authored), (1, 1));
    let undo = Edit::Undo {
        author: "scenes/level.ron".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo);
    let before = (cx.dev.counts.edits, cx.dev.counts.authored);
    assert_eq!(before, (2, 2));
    assert_eq!(at(&cx), Transform::IDENTITY);
    // Broken, it changes nothing. Fixed, it's compared with the file as last applied, which the
    // undo didn't change. So the world stays as it is except for what the save changes.
    save(&path, "(entities: {", 4);
    look_now(&mut cx, &mut stack);
    let failed = cx.dev.reload.as_ref().expect("a refusal");
    assert_eq!(failed.path, "scenes/level.ron");
    assert_eq!(failed.attempt, 2);
    assert_eq!(failed.error.as_deref(), Some("scene.syntax"));
    assert_eq!((cx.dev.counts.edits, cx.dev.counts.authored), before);
    assert_eq!(at(&cx), Transform::IDENTITY);
    assert_eq!(&*cx.scene.scenes.files[0].text, new);
    let turned = Transform {
        scale: Vec3::splat(2.0),
        ..moved
    };
    file.insert(a, turned).expect("alive");
    save(&path, &file.save_scene(&[a]).expect("saved"), 6);
    look_now(&mut cx, &mut stack);
    let fixed = cx.dev.reload.as_ref().expect("applied");
    assert_eq!((fixed.attempt, fixed.error.as_ref()), (3, None));
    assert_eq!((cx.dev.counts.edits, cx.dev.counts.authored), (3, 3));
    assert_eq!(
        at(&cx),
        Transform {
            scale: Vec3::splat(2.0),
            ..Transform::IDENTITY
        }
    );
}

/// A save changing only an entity the game deleted since applies as nothing, and is logged.
#[test]
fn a_save_changing_what_the_game_deleted_applies_nothing_and_is_logged() {
    let logged = crate::testing::logged();
    let dir = Scratch::new("scene-files-left-out");
    let (mut file, ids) = project(&dir.0, 2);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    let gone = cx.world().entity(ids[0]).expect("loaded");
    cx.world_mut().despawn(gone).expect("alive");
    let moved = file.entity(ids[0]).expect("alive");
    let at = Transform {
        translation: DVec3::X,
        ..Transform::IDENTITY
    };
    file.insert(moved, at).expect("alive");
    let roots: Vec<Entity> = ids
        .iter()
        .map(|&id| file.entity(id).expect("alive"))
        .collect();
    let text = file.save_scene(&roots).expect("saved");
    save(&dir.0.join("scenes").join("main.ron"), &text, 2);
    look_now(&mut cx, &mut stack);
    assert!(authors(&cx).is_empty(), "nothing to apply");
    assert_eq!(&*cx.scene.scenes.files[0].text, text, "applied");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        codes.iter().any(|code| code == "scene.applied"),
        "{codes:?}"
    );
}

/// What `scene.applied` says of the entities left out.
///
/// It names the first five, each by name and ID or only by ID, then says how many more. It says
/// nothing for none.
#[test]
fn scene_applied_names_the_first_entities_left_out_and_counts_the_rest() {
    assert_eq!(watch::left_out_told(&[]), "");
    let id = |n| EntityId::new(n).expect("not zero");
    let one = watch::left_out_told(&[(id(0xab), Some("Enemy 3".to_owned()))]);
    assert_eq!(
        one,
        ", leaving out its changes to entities the world has deleted since: Enemy 3 \
         (00000000000000ab); reloading the scene brings them back"
    );
    let seven: Vec<_> = (1..=7).map(|n| (id(n), None)).collect();
    let told = watch::left_out_told(&seven);
    assert!(
        told.contains(": 0000000000000001, ") && told.contains("0000000000000005 and 2 more;"),
        "{told}"
    );
    assert!(!told.contains("0000000000000006"), "{told}");
}

/// A scene file saved while a copy plays applies to the copy and to the world as edited.
///
/// Each world applies it as the file's own edit. The next look after `stop` applies nothing more.
#[test]
fn a_scene_file_saved_while_a_copy_plays_applies_to_both_worlds() {
    let dir = Scratch::new("scene-files-play");
    fs::create_dir_all(dir.0.join("scenes")).expect("a directory");
    let path = dir.0.join("scenes").join("level.ron");
    let mut file = crate::World::seeded(1);
    let a = file.spawn(Transform::IDENTITY);
    save(&path, &file.save_scene(&[a]).expect("saved"), 0);
    let mut cx = Context::seeded(2).root(&dir.0);
    let roots = cx.load_scene_file(&path).expect("loaded");
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    stack.play(&mut cx, 0);
    let moved = Transform {
        translation: DVec3::new(1.0, 2.0, 3.0),
        ..Transform::IDENTITY
    };
    file.insert(a, moved).expect("alive");
    save(&path, &file.save_scene(&[a]).expect("saved"), 2);
    look_now(&mut cx, &mut stack);
    let at = |cx: &Context| *cx.world().get::<Transform>(roots[0]).expect("one");
    assert_eq!(at(&cx), moved, "the copy");
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(at(&cx), moved, "the world as edited");
    look_now(&mut cx, &mut stack);
    assert_eq!(at(&cx), moved, "the world as edited");
    let logs = cx.scene.authors.logs(cx.world());
    let edits: Vec<(&str, usize)> = logs
        .map(|(author, log)| (author, log.edits().len()))
        .collect();
    assert_eq!(edits, [("scenes/level.ron", 1)], "applied once");
}

/// While a copy plays, a client's edits pass through to the world as edited, as the copy's log
/// applied them.
///
/// So a create there takes the ID the copy drew, and a save writes the edits but not what the
/// copy's ticks did. An undo or redo passes where both logs would step the same edit. An edit the
/// world as edited refused, of an entity only the copy has, isn't undone there.
#[test]
fn a_clients_edits_while_a_copy_plays_pass_through_to_the_world_as_edited() {
    let dir = Scratch::new("scene-files-through");
    let (mut cx, mut stack, id) = playing(&dir);
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 2.0)]);
    assert_eq!((x(cx.world(), id), x(held(&cx), id)), (2.0, 2.0));
    // As the copy's ticks might.
    let ticks = |operations| Edit::Apply {
        author: "ticks".to_owned(),
        operations,
    };
    cx.apply_edit(ticks(vec![set_x(id, 9.0)])).expect("set");
    assert_eq!(x(held(&cx), id), 2.0, "the copy's alone");
    let made = apply(&mut cx, &mut stack, "gg", vec![create()]);
    let [made] = made[..] else {
        panic!("one made: {made:?}");
    };
    assert!(held(&cx).entity(made).is_some(), "under the copy's ID");
    open_scene::save(&mut cx, None, false).expect("saved");
    let saved = load_transforms(&fs::read_to_string(dir.0.join("scenes/main.ron")).expect("read"));
    assert_eq!(saved.query::<Entity>().count(), 2);
    assert_eq!(x(&saved, id), 2.0, "without the ticks' edits");
    assert!(saved.entity(made).is_some(), "the scene owns what it made");
    let undo = || Edit::Undo {
        author: "gg".to_owned(),
        force: false,
    };
    let redo = || Edit::Redo {
        author: "gg".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo());
    assert!(cx.world().entity(made).is_none() && held(&cx).entity(made).is_none());
    client(&mut cx, &mut stack, redo());
    assert!(cx.world().entity(made).is_some() && held(&cx).entity(made).is_some());
    let theirs = EntityId::new(0xc0de).expect("not zero");
    let create = Operation::Create {
        entity: Some(theirs),
        parent: None,
        components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
    };
    cx.apply_edit(ticks(vec![create])).expect("made");
    apply(&mut cx, &mut stack, "gg", vec![set_x(theirs, 5.0)]);
    assert!(held(&cx).entity(theirs).is_none());
    client(&mut cx, &mut stack, undo());
    assert_eq!(x(cx.world(), theirs), 0.0, "undone in the copy");
    assert!(
        held(&cx).entity(made).is_some(),
        "another edit, not undone there"
    );
    client(&mut cx, &mut stack, undo());
    assert!(cx.world().entity(made).is_none() && held(&cx).entity(made).is_none());
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(x(cx.world(), id), 2.0);
    assert!(cx.world().entity(made).is_none() && cx.world().entity(theirs).is_none());
}

/// The world as edited that `play` held aside.
fn held(cx: &Context) -> &World {
    &cx.dev.edited.as_ref().expect("a copy plays").world
}

/// A context of a project of one entity, its copy playing; and that entity's ID.
fn playing(dir: &Scratch) -> (Context, Stack, EntityId) {
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    stack.play(&mut cx, 0);
    (cx, stack, ids[0])
}

#[test]
fn a_kept_reference_names_the_same_entity_after_undo_stop_and_reopen() {
    use crate::CameraFollow;

    let dir = Scratch::new("scene-reference");
    let (mut cx, mut stack, camera) = playing(&dir);
    // In the edited world the same slots will hold A and B.
    let only_play = cx.world_mut().spawn(Transform::IDENTITY);
    let [a, b] = apply(&mut cx, &mut stack, "gg", vec![create(), create()])[..] else {
        panic!("two targets");
    };
    let target = cx.world().entity(a).expect("A");
    assert_eq!(held(&cx).id(target), Some(b));
    let follow = |target| CameraFollow {
        target: Some(target),
        ..CameraFollow::default()
    };
    let looking_at = |world: &World| {
        let camera = world.entity(camera).expect("camera");
        let target = world.get::<CameraFollow>(camera)?.target?;
        world.id(target)
    };
    let add = Operation::Add {
        entity: camera,
        component: "CameraFollow".into(),
        value: follow(target).to_value(),
    };
    apply(&mut cx, &mut stack, "gg", vec![add]);
    assert_eq!(looking_at(held(&cx)), Some(a));
    for (edit, expected) in [
        (
            Edit::Undo {
                author: "gg".into(),
                force: false,
            },
            None,
        ),
        (
            Edit::Redo {
                author: "gg".into(),
                force: false,
            },
            Some(a),
        ),
    ] {
        client(&mut cx, &mut stack, edit);
        assert!(stack.take_not_kept().is_none());
        assert_eq!(looking_at(cx.world()), expected);
        assert_eq!(looking_at(held(&cx)), expected);
    }
    let amend = |target| Edit::Amend {
        author: "gg".into(),
        gesture: 1,
        operations: vec![Operation::Set {
            entity: camera,
            component: "CameraFollow".into(),
            path: "target".into(),
            value: follow(target).target.to_value(),
        }],
    };
    client(&mut cx, &mut stack, amend(only_play));
    let refused = stack.take_not_kept().expect("missing in the edited world");
    assert_eq!(refused.code(), "play.not_kept");
    assert!(
        refused
            .to_string()
            .contains(&cx.world().id(only_play).expect("alive").to_string())
    );
    assert_eq!(looking_at(held(&cx)), Some(a));
    open_scene::save(&mut cx, None, false).expect("saved");
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(looking_at(cx.world()), Some(a));
    assert_eq!(looking_at(started(&dir.0).world()), Some(a));
}

/// An edit of only the copy (the API's `play`) stays out of the world as edited.
///
/// So does undoing or redoing it, unwarned, even where the world as edited's last edit has the
/// same operations. The client's other edits pass through as before. They include an edit that
/// takes the place of an edit of only the copy, which it drops.
#[test]
fn an_edit_of_the_copy_alone_stays_out_of_the_world_as_edited() {
    let logged = crate::testing::logged();
    let dir = Scratch::new("scene-files-play-alone");
    let (mut cx, mut stack, id) = playing(&dir);
    let play = |cx: &mut Context, stack: &mut Stack, x: f32| {
        let edit = Edit::Apply {
            author: "gg".to_owned(),
            operations: vec![set_x(id, x)],
        };
        match stack.offer(cx, edit, true) {
            Offered::Now(done) => done.unwrap_or_else(|error| panic!("{error:#}")),
            Offered::Later(_) => panic!("applied now, outside a lockstep session"),
        };
    };
    let step = |cx: &mut Context, stack: &mut Stack, undo: bool| {
        let author = "gg".to_owned();
        let edit = if undo {
            Edit::Undo {
                author,
                force: false,
            }
        } else {
            Edit::Redo {
                author,
                force: false,
            }
        };
        client(cx, stack, edit);
        (x(cx.world(), id), x(held(cx), id))
    };
    let both = |cx: &Context| (x(cx.world(), id), x(held(cx), id));
    let revisions = |cx: &Context| (cx.dev.counts.edits, cx.dev.counts.authored);
    assert_eq!(revisions(&cx), (1, 0), "play");
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 2.0)]);
    assert_eq!(revisions(&cx), (2, 1), "one edit in both worlds");
    play(&mut cx, &mut stack, 7.0);
    assert_eq!(both(&cx), (7.0, 2.0));
    // The world as edited's last edit's operations.
    play(&mut cx, &mut stack, 2.0);
    assert_eq!(step(&mut cx, &mut stack, true), (7.0, 2.0));
    assert_eq!(step(&mut cx, &mut stack, true), (2.0, 2.0));
    assert_eq!(step(&mut cx, &mut stack, false), (7.0, 2.0));
    assert_eq!(revisions(&cx), (7, 1), "five steps in the copy");
    open_scene::save(&mut cx, None, false).expect("saved");
    let saved = load_transforms(&fs::read_to_string(dir.0.join("scenes/main.ron")).expect("read"));
    assert_eq!(x(&saved, id), 2.0, "without the copy's own edits");
    assert_eq!(both(&cx), (7.0, 2.0), "save leaves both worlds alone");
    // In the place of the undone edit of only the copy.
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 5.0)]);
    assert_eq!(both(&cx), (5.0, 5.0));
    assert_eq!(step(&mut cx, &mut stack, true), (7.0, 2.0));
    assert_eq!(step(&mut cx, &mut stack, true), (2.0, 2.0));
    assert_eq!(step(&mut cx, &mut stack, true), (0.0, 0.0));
    assert_eq!(revisions(&cx), (11, 4), "the copy's undo stayed there");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        !codes.iter().any(|code| code == "play.not_kept"),
        "{codes:?}"
    );
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(revisions(&cx), (12, 4), "stop");
    assert_eq!(x(cx.world(), id), 0.0);
}

/// Refuses `edit` in the copy, as `stack` offers it. Returns the code.
fn refused(cx: &mut Context, stack: &mut Stack, edit: Edit) -> String {
    match stack.offer(cx, edit, false) {
        Offered::Now(Err(error)) => error.code().to_string(),
        Offered::Now(Ok(done)) => panic!("refused, not {done:?}"),
        Offered::Later(_) => panic!("applied now, outside a lockstep session"),
    }
}

/// While a copy plays, an edit the copy takes and the world as edited refuses gives its refusal to
/// the edit's answer.
///
/// An edit of an entity the copy's code spawned is the copy's alone. An edit both worlds take, or
/// one of only the copy, gives none.
#[test]
fn an_edit_the_world_as_edited_refuses_answers_its_refusal() {
    let dir = Scratch::new("scene-files-through-not-kept");
    let (mut cx, mut stack, id) = playing(&dir);
    let spawned = cx.world_mut().spawn(Transform::IDENTITY);
    let spawned = cx.world().id(spawned).expect("alive");
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 2.0)]);
    assert!(stack.take_not_kept().is_none(), "both worlds took it");
    apply(&mut cx, &mut stack, "gg", vec![set_x(spawned, 3.0)]);
    let refused = stack.take_not_kept().expect("refused");
    assert_eq!(refused.code(), "play.not_kept");
    assert!(
        refused.to_string().contains("playing copy's alone"),
        "{refused:#}"
    );
    assert!(stack.take_not_kept().is_none(), "taken once");
    let alone = Edit::Apply {
        author: "gg".to_owned(),
        operations: vec![set_x(spawned, 4.0)],
    };
    match stack.offer(&mut cx, alone, true) {
        Offered::Now(done) => done.unwrap_or_else(|error| panic!("{error:#}")),
        Offered::Later(_) => panic!("applied now, outside a lockstep session"),
    };
    assert!(stack.take_not_kept().is_none(), "the copy's alone");
    assert_eq!((x(cx.world(), spawned), x(held(&cx), id)), (4.0, 2.0));
}

/// While a copy plays, an undo over another author's later set is refused and kept in both logs.
///
/// Forced, it goes over theirs in both worlds. Their set of only the copy refuses it in the copy.
#[test]
fn an_undo_over_another_authors_set_is_kept_in_both_worlds_until_forced() {
    let logged = crate::testing::logged();
    let dir = Scratch::new("scene-files-through-overwrites");
    let (mut cx, mut stack, id) = playing(&dir);
    let both = |cx: &Context| (x(cx.world(), id), x(held(cx), id));
    let undo = |force| Edit::Undo {
        author: "gg".to_owned(),
        force,
    };
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 2.0)]);
    apply(&mut cx, &mut stack, "editor", vec![set_x(id, 3.0)]);
    let overwrites = "ops.overwrites".to_owned();
    assert_eq!(refused(&mut cx, &mut stack, undo(false)), overwrites);
    assert_eq!(both(&cx), (3.0, 3.0));
    client(&mut cx, &mut stack, undo(true));
    assert_eq!(both(&cx), (0.0, 0.0));
    let redo = Edit::Redo {
        author: "gg".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, redo);
    assert_eq!(both(&cx), (3.0, 3.0));
    let alone = Edit::Apply {
        author: "editor".to_owned(),
        operations: vec![set_x(id, 4.0)],
    };
    match stack.offer(&mut cx, alone, true) {
        Offered::Now(done) => done.unwrap_or_else(|error| panic!("{error:#}")),
        Offered::Later(_) => panic!("applied now, outside a lockstep session"),
    };
    assert_eq!(refused(&mut cx, &mut stack, undo(false)), overwrites);
    assert_eq!(both(&cx), (4.0, 3.0));
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        !codes.iter().any(|code| code == "play.not_kept"),
        "{codes:?}"
    );
}

/// A copy plays with copies of the authors' logs, so its undo steps on into edits made before
/// `play`.
///
/// It does so in both worlds, and so does its redo: a create's redo takes back the entity under its
/// ID. They do the same after a `stop` and another `play`.
#[test]
fn a_copys_undo_steps_on_into_edits_made_before_play() {
    let logged = crate::testing::logged();
    let dir = Scratch::new("scene-files-through-before");
    let (_, ids) = project(&dir.0, 1);
    let id = ids[0];
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    let step = |cx: &mut Context, stack: &mut Stack, undo: bool| {
        let (author, force) = ("gg".to_owned(), false);
        let edit = if undo {
            Edit::Undo { author, force }
        } else {
            Edit::Redo { author, force }
        };
        client(cx, stack, edit);
    };
    let both = |cx: &Context| (x(cx.world(), id), x(held(cx), id));
    let made_in = |cx: &Context, made| {
        let [copy, edited] = [cx.world(), held(cx)].map(|world| world.entity(made).is_some());
        (copy, edited)
    };
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 2.0)]);
    let made = apply(&mut cx, &mut stack, "gg", vec![create()]);
    let [made] = made[..] else {
        panic!("one made: {made:?}");
    };
    stack.play(&mut cx, 0);
    step(&mut cx, &mut stack, true);
    assert_eq!(
        made_in(&cx, made),
        (false, false),
        "the create undone in both"
    );
    step(&mut cx, &mut stack, true);
    assert_eq!(both(&cx), (0.0, 0.0));
    step(&mut cx, &mut stack, false);
    assert_eq!(both(&cx), (2.0, 2.0));
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(x(cx.world(), id), 2.0);
    stack.play(&mut cx, 0);
    step(&mut cx, &mut stack, true);
    assert_eq!(both(&cx), (0.0, 0.0));
    step(&mut cx, &mut stack, false);
    step(&mut cx, &mut stack, false);
    assert_eq!(made_in(&cx, made), (true, true), "under its ID in both");
    assert_eq!(both(&cx), (2.0, 2.0));
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        !codes.iter().any(|code| code == "play.not_kept"),
        "{codes:?}"
    );
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert!(cx.world().entity(made).is_some());
}

/// A frame of `stack`'s as far as the game's own Inspector goes.
///
/// The edits it sent apply as the frame starts. The layers update, then draw their UI in a pass of
/// egui's.
fn inspector_frame(cx: &mut Context, stack: &mut Stack) {
    stack.author(cx);
    stack.update(cx, Duration::ZERO);
    let egui = crate::egui_context();
    let mut dock = crate::dock::Dock::new(None, crate::chrome::Chrome::Os, None, false, &[]);
    let mut output = egui.run_ui(egui::RawInput::default(), |root| {
        dock.begin(root);
        stack.dev_ui(cx, &mut crate::DevUi::new(root, &mut dock));
        dock.end(root);
    });
    output.textures_delta.clear();
}

/// The game's own Inspector edits as author `inspector`, a client's peer.
///
/// The run applies what it sent as the next frame starts, ticking or not.
///
/// - Stopped, with no tick, its create applies, joins the open scene and leaves it unsaved. Its
///   next update picks what it made.
/// - While a copy plays, its sets pass through to the world as edited, and a client undoes and
///   redoes them in both as that author's.
/// - `stop` brings back the world as edited with them.
#[test]
fn the_games_own_inspector_edits_as_an_author_between_ticks() {
    let logged = crate::testing::logged();
    let dir = Scratch::new("scene-files-inspector");
    let (_, ids) = project(&dir.0, 1);
    let id = ids[0];
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let inspector = crate::Inspector::default();
    let link = inspector.link();
    stack.push_overlay(inspector);
    look_now(&mut cx, &mut stack);
    cx.scene.scenes.open.edited = false;
    let components = vec![("Transform".into(), Transform::IDENTITY.to_value())];
    link.create(components);
    inspector_frame(&mut cx, &mut stack);
    assert_eq!(
        cx.world().query::<&Transform>().count(),
        1,
        "sent, not applied"
    );
    inspector_frame(&mut cx, &mut stack);
    let made = cx.scene.scenes.open.made.clone();
    let [made] = made[..] else {
        panic!("one made into the open scene: {made:?}");
    };
    assert!(cx.world().entity(made).is_some());
    assert!(cx.scene.scenes.open.edited, "unsaved");
    assert_eq!(link.picked(), Some(made));
    assert_eq!(authors(&cx), ["inspector"]);
    stack.play(&mut cx, 0);
    // The copy is another world, which its next update finds.
    inspector_frame(&mut cx, &mut stack);
    link.set(id, "Transform", "translation.x", Value::F64(3.0));
    link.seal();
    inspector_frame(&mut cx, &mut stack);
    inspector_frame(&mut cx, &mut stack);
    let both = |cx: &Context| (x(cx.world(), id), x(held(cx), id));
    assert_eq!(both(&cx), (3.0, 3.0));
    let step = |cx: &mut Context, stack: &mut Stack, undo: bool| {
        let (author, force) = ("inspector".to_owned(), false);
        let edit = if undo {
            Edit::Undo { author, force }
        } else {
            Edit::Redo { author, force }
        };
        client(cx, stack, edit);
    };
    step(&mut cx, &mut stack, true);
    assert_eq!(both(&cx), (0.0, 0.0));
    step(&mut cx, &mut stack, false);
    assert_eq!(both(&cx), (3.0, 3.0));
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(x(cx.world(), id), 3.0);
    assert!(cx.world().entity(made).is_some());
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        !codes.iter().any(|code| code == "play.not_kept"),
        "{codes:?}"
    );
}

/// An edit the copy refuses, except an amend, ends its author's gesture in the world as edited too.
///
/// The next amend starts an edit of its own in both worlds, so an undo takes back the same in
/// both.
#[test]
fn a_refused_edit_ends_a_gesture_in_both_worlds() {
    let dir = Scratch::new("scene-files-through-gesture");
    let (mut cx, mut stack, id) = playing(&dir);
    let amend = |x| Edit::Amend {
        author: "gg".to_owned(),
        gesture: 1,
        operations: vec![set_x(id, x)],
    };
    client(&mut cx, &mut stack, amend(1.0));
    let gone = EntityId::new(0xdead).expect("not zero");
    let set_gone = Edit::Apply {
        author: "gg".to_owned(),
        operations: vec![set_x(gone, 2.0)],
    };
    assert_eq!(refused(&mut cx, &mut stack, set_gone), "ecs.no_entity");
    client(&mut cx, &mut stack, amend(3.0));
    let undo = Edit::Undo {
        author: "gg".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo);
    assert_eq!((x(cx.world(), id), x(held(&cx), id)), (1.0, 1.0));
}

/// An append the copy refuses rolls back and drops the edit it adds to.
///
/// The world as edited undoes that edit.
#[test]
fn a_refused_append_drops_its_edit_in_both_worlds() {
    let dir = Scratch::new("scene-files-through-append");
    let (mut cx, mut stack, _) = playing(&dir);
    let made = apply(&mut cx, &mut stack, "gg", vec![create()]);
    let [made] = made[..] else {
        panic!("one made: {made:?}");
    };
    let gone = EntityId::new(0xdead).expect("not zero");
    let append = Edit::Append {
        author: "gg".to_owned(),
        operations: vec![set_x(gone, 2.0)],
    };
    assert_eq!(refused(&mut cx, &mut stack, append), "ecs.no_entity");
    assert!(cx.world().entity(made).is_none(), "rolled back in the copy");
    assert!(
        held(&cx).entity(made).is_none(),
        "undone in the world as edited"
    );
}

/// Once the copy restarts its scene, edits pass through to the world as edited as before.
///
/// An undo the copy refuses for the change (`ops.scene_changed`) passes nothing, and keeps its
/// edit.
#[test]
fn a_copy_that_restarted_its_scene_passes_edits_through() {
    let dir = Scratch::new("scene-files-through-changed");
    let (mut cx, mut stack, id) = playing(&dir);
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 2.0)]);
    change(&mut cx, "scenes/main.ron");
    assert_eq!(x(cx.world(), id), 2.0, "restarted as edited");
    // So it does once its file is saved around the edit, which the file still lacks.
    let path = dir.0.join("scenes/main.ron");
    let mut file = load_transforms(&fs::read_to_string(&path).expect("read"));
    let root = file.entity(id).expect("alive");
    let placed = file.get_mut::<Transform>(root).expect("placed");
    placed.translation.y = 1.0;
    save(&path, &file.save_scene(&[root]).expect("saved"), 1);
    look_now(&mut cx, &mut stack);
    change(&mut cx, "scenes/main.ron");
    let at = cx
        .world()
        .entity(id)
        .and_then(|root| cx.world().get::<Transform>(root));
    let at = at.expect("placed").translation;
    assert_eq!((at.x, at.y), (2.0, 1.0), "restarted as edited and saved");
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 5.0)]);
    assert_eq!((x(cx.world(), id), x(held(&cx), id)), (5.0, 5.0));
    let undo = || step("gg", true);
    client(&mut cx, &mut stack, undo());
    assert_eq!((x(cx.world(), id), x(held(&cx), id)), (2.0, 2.0));
    let code = refused(&mut cx, &mut stack, undo());
    assert_eq!(code, "ops.scene_changed");
    assert_eq!(x(held(&cx), id), 2.0, "not undone there");
    // A drag that goes on over a restart is two edits, in both worlds.
    let drag = |x| Edit::Amend {
        author: "gg".to_owned(),
        gesture: 1,
        operations: vec![set_x(id, x)],
    };
    client(&mut cx, &mut stack, drag(6.0));
    change(&mut cx, "scenes/main.ron");
    client(&mut cx, &mut stack, drag(7.0));
    client(&mut cx, &mut stack, undo());
    assert_eq!((x(cx.world(), id), x(held(&cx), id)), (6.0, 6.0));
    stack.stop(&mut cx);
    client(&mut cx, &mut stack, undo());
    assert_eq!(x(cx.world(), id), 2.0);
    client(&mut cx, &mut stack, undo());
    assert_eq!(x(cx.world(), id), 0.0, "undone once stopped");
    // An undo of what the file was saved with is an edit it lacks too, though no log has one left.
    client(&mut cx, &mut stack, step("gg", false));
    open_scene::save(&mut cx, None, false).expect("saved");
    client(&mut cx, &mut stack, undo());
    let text = fs::read_to_string(&path).expect("read");
    save(&path, &text.replace("(2.0, 1.0,", "(2.0, 3.0,"), 2);
    look_now(&mut cx, &mut stack);
    stack.play(&mut cx, 0);
    change(&mut cx, "scenes/main.ron");
    assert_eq!((x(cx.world(), id), x(held(&cx), id)), (0.0, 0.0));
}

fn step(author: &str, undo: bool) -> Edit {
    let (author, force) = (author.to_owned(), false);
    match undo {
        true => Edit::Undo { author, force },
        false => Edit::Redo { author, force },
    }
}

/// Changes the playing copy's scene, as its ticks do.
fn change(cx: &mut Context, scene: &str) {
    cx.world_mut().change_scene(scene);
    cx.change_asked_scene();
    cx.confirm_scene();
    assert_eq!(cx.world().scene(), Some(scene));
}

/// [`playing`], with `scenes/<name>.ron` of one entity for each of `levels`, and their IDs.
fn playing_levels<const N: usize>(
    dir: &Scratch,
    levels: [&str; N],
) -> (Context, Stack, EntityId, [EntityId; N]) {
    fs::create_dir_all(dir.0.join("scenes")).expect("a directory");
    let mut seed = 40;
    let ids = levels.map(|level| {
        seed += 1;
        let mut world = World::seeded(seed);
        let root = world.spawn(Transform::IDENTITY);
        let text = world.save_scene(&[root]).expect("saved");
        save(&dir.0.join(format!("scenes/{level}.ron")), &text, 0);
        world.id(root).expect("alive")
    });
    let (cx, stack, main) = playing(dir);
    (cx, stack, main, ids)
}

/// The world that keeps edits of the scene the copy plays.
fn keeping(cx: &Context) -> &World {
    cx.kept_world(cx.keeper_made().expect("a scene that takes edits"))
}

/// Edits of the scenes a playing copy changes to are kept as those scenes' unsaved edits.
///
/// - They undo and redo in both worlds as the copy plays. Only what the copy's code spawned isn't
///   kept.
/// - The copy shows them whenever it comes back to the scene.
/// - A stop brings back the world as edited without them, and they stay.
/// - A save writes every scene that has unsaved edits, and no other.
#[test]
fn edits_of_the_scenes_a_copy_changes_to_are_kept_and_saved() {
    let dir = Scratch::new("scene-files-through-levels");
    let (mut cx, mut stack, main, [first, second]) = playing_levels(&dir, ["first", "second"]);
    let read = |name: &str| fs::read_to_string(dir.0.join("scenes").join(name)).expect("read");
    let on_disk = ["main.ron", "first.ron", "second.ron"].map(read);
    let both = |cx: &Context, id| (x(cx.world(), id), x(keeping(cx), id));

    change(&mut cx, "scenes/first.ron");
    assert!(cx.keeper_made().is_none(), "none before an edit");
    apply(&mut cx, &mut stack, "gg", vec![set_x(first, 5.0)]);
    let made = apply(&mut cx, &mut stack, "gg", vec![create()])[0];
    assert!(stack.take_not_kept().is_none());
    assert_eq!(cx.kept_in(), Some("scenes/first.ron"));
    assert_eq!(both(&cx, first), (5.0, 5.0));
    let there = |cx: &Context| [cx.world(), keeping(cx)].map(|world| world.entity(made).is_some());
    client(&mut cx, &mut stack, step("gg", true));
    assert_eq!(there(&cx), [false, false]);
    client(&mut cx, &mut stack, step("gg", true));
    assert_eq!(both(&cx, first), (0.0, 0.0));
    client(&mut cx, &mut stack, step("gg", false));
    client(&mut cx, &mut stack, step("gg", false));
    assert_eq!((both(&cx, first), there(&cx)), ((5.0, 5.0), [true, true]));
    assert!(stack.take_not_kept().is_none());

    let spawned = cx.world_mut().spawn(Transform::IDENTITY);
    let spawned = cx.world().id(spawned).expect("alive");
    apply(&mut cx, &mut stack, "gg", vec![set_x(spawned, 3.0)]);
    let refused = stack.take_not_kept().expect("the copy's alone");
    assert_eq!(refused.code(), "play.not_kept");

    change(&mut cx, "scenes/second.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(second, 7.0)]);
    assert_eq!(both(&cx, second), (7.0, 7.0));
    change(&mut cx, "scenes/main.ron");
    assert_eq!(cx.kept_in(), None);
    assert_eq!(both(&cx, main), (0.0, 0.0));
    change(&mut cx, "scenes/first.ron");
    assert_eq!((both(&cx, first), there(&cx)), ((5.0, 5.0), [true, true]));

    stack.stop(&mut cx);
    assert_eq!(x(cx.world(), main), 0.0);
    assert!(cx.world().entity(first).is_none());
    assert!(!unsaved(&mut cx, 0), "the open scene has no edits");
    let kept = kept_unsaved(&mut cx);
    assert_eq!(kept, ["scenes/first.ron", "scenes/second.ron"]);
    let over = open_scene::SaveTo {
        file: (
            dir.0.join("scenes/first.ron"),
            "scenes/first.ron".to_owned(),
        ),
        replace: true,
    };
    let refused = open_scene::save(&mut cx, Some(over), false).expect_err("its own edits");
    assert_eq!(refused.code(), "scene.watched");
    assert_eq!(["main.ron", "first.ron", "second.ron"].map(read), on_disk);
    fs::write(dir.0.join("scenes/main.ron"), "(entities: {})").expect("written");
    open_scene::save(&mut cx, None, false).expect("saved");
    assert_eq!(read("main.ron"), "(entities: {})", "no edits to save");
    let saved = load_transforms(&read("first.ron"));
    assert_eq!(x(&saved, first), 5.0);
    assert!(saved.entity(made).is_some() && saved.entity(spawned).is_none());
    assert_eq!(x(&load_transforms(&read("second.ron")), second), 7.0);
    assert!(kept_unsaved(&mut cx).is_empty());
}

/// A scene edited as a copy played it opens as edited, whatever `discard` says of the open scene's
/// edits. Its authors undo those edits there. Opened again to discard them, it's as on disk.
#[test]
fn a_scene_edited_in_play_opens_as_edited_and_undoes() {
    let dir = Scratch::new("scene-files-through-opened");
    let (mut cx, mut stack, main, [level]) = playing_levels(&dir, ["level"]);
    apply(&mut cx, &mut stack, "gg", vec![set_x(main, 2.0)]);
    change(&mut cx, "scenes/level.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(level, 4.0)]);
    let made = apply(&mut cx, &mut stack, "gg", vec![create()])[0];
    apply(&mut cx, &mut stack, "gg", vec![set_x(level, 5.0)]);
    stack.stop(&mut cx);
    let file = || {
        let path = dir.0.join("scenes/level.ron");
        (path, "scenes/level.ron".to_owned())
    };
    let refused = check_open(&mut cx, file(), 0, false)
        .err()
        .expect("unsaved");
    assert_eq!(refused.code(), "scene.unsaved");
    let opening = check_open(&mut cx, file(), 0, true).expect("opens");
    open(&mut cx, &mut stack, opening).expect("opened");
    assert_eq!(x(cx.world(), level), 5.0);
    assert!(cx.world().entity(made).is_some() && cx.world().entity(main).is_none());
    assert!(unsaved(&mut cx, 0) && kept_unsaved(&mut cx).is_empty());
    client(&mut cx, &mut stack, step("gg", true));
    assert_eq!(x(cx.world(), level), 4.0);
    client(&mut cx, &mut stack, step("gg", true));
    assert!(cx.world().entity(made).is_none());
    client(&mut cx, &mut stack, step("gg", true));
    assert!(!unsaved(&mut cx, 0), "as its file again");
    client(&mut cx, &mut stack, step("gg", false));
    let opening = check_open(&mut cx, file(), 0, true).expect("opens");
    open(&mut cx, &mut stack, opening).expect("opened");
    assert_eq!(x(cx.world(), level), 0.0, "discarded");
}

/// A duplicate gives the scene edited in play the copies it gives the copy that plays, though a
/// change of scene or a restart left the two with children in other orders.
#[test]
fn a_duplicate_in_a_scene_edited_in_play_is_alike_in_both_worlds() {
    let dir = Scratch::new("scene-files-through-duplicate");
    let (mut cx, mut stack, _, [level]) = playing_levels(&dir, ["level"]);
    change(&mut cx, "scenes/level.ron");
    for at in 1..=5 {
        let mut under = create();
        if let Operation::Create { parent, .. } = &mut under {
            *parent = Some(level);
        }
        let child = apply(&mut cx, &mut stack, "gg", vec![under])[0];
        apply(&mut cx, &mut stack, "gg", vec![set_x(child, at as f32)]);
    }
    let file = snapshot_file(&cx);
    for restarted in [false, true] {
        if restarted {
            let file = Snapshot::parse(file.clone(), "kept".to_owned(), "Tested").expect("read");
            cx = Context::seeded(6).project(&dir.0).expect("the project");
            stack = Stack::default();
            stack.restore(&mut cx, &file, true).expect("restored");
        } else {
            change(&mut cx, "scenes/main.ron");
            change(&mut cx, "scenes/level.ron");
        }
        let duplicate = Operation::Duplicate {
            entity: level,
            copies: Vec::new(),
        };
        let copies = apply(&mut cx, &mut stack, "gg", vec![duplicate]);
        let places = |world: &World| copies.iter().map(|&id| x(world, id)).collect::<Vec<_>>();
        assert_eq!(places(keeping(&cx)), places(cx.world()), "{restarted}");
    }
}

/// Undoing deletions in a scene edited in play gives back those entities, though the copy that took
/// the deletions has stopped, another has played since and the scene has opened.
///
/// - No later entity of the scene has the ID of one.
/// - No handle from before the open names one.
#[test]
fn a_deletion_in_a_scene_edited_in_play_undoes_after_another_play() {
    let dir = Scratch::new("scene-files-through-deleted");
    let (mut cx, mut stack, _, [_]) = playing_levels(&dir, ["level"]);
    change(&mut cx, "scenes/level.ron");
    let doomed = [(); 2].map(|()| apply(&mut cx, &mut stack, "gg", vec![create()])[0]);
    for entity in doomed {
        apply(
            &mut cx,
            &mut stack,
            "gg",
            vec![Operation::Delete { entity }],
        );
    }
    stack.stop(&mut cx);
    stack.play(&mut cx, 0);
    change(&mut cx, "scenes/level.ron");
    let later = apply(&mut cx, &mut stack, "other", vec![create()])[0];
    assert!(stack.take_not_kept().is_none());
    assert!(!doomed.contains(&later));
    stack.stop(&mut cx);
    apply(&mut cx, &mut stack, "gg", vec![create(); 5]);
    let before: Vec<Entity> = cx.world().entities(None).expect("all").collect();
    let path = dir.0.join("scenes/level.ron");
    let opening = check_open(&mut cx, (path, "scenes/level.ron".to_owned()), 0, true);
    open(&mut cx, &mut stack, opening.expect("opens")).expect("opened");
    for _ in doomed {
        client(&mut cx, &mut stack, step("gg", true));
    }
    let there = [doomed[0], doomed[1], later].map(|id| cx.world().entity(id).is_some());
    assert_eq!(there, [true; 3]);
    for handle in before {
        assert_eq!(cx.world().id(handle), None, "{handle} names another entity");
    }
}

/// A save of a kept scene's file applies to it around its unsaved edits, whether the copy plays the
/// scene, plays another, came back to it or has stopped. One it refused, for a type the build
/// lacked, applies as it's read again once a restart brings the type.
#[test]
fn a_kept_scene_takes_its_files_saves() {
    let dir = Scratch::new("scene-files-through-file");
    let (mut cx, mut stack, _, [level]) = playing_levels(&dir, ["level"]);
    let path = dir.0.join("scenes/level.ron");
    change(&mut cx, "scenes/level.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(level, 5.0)]);
    let y = |world: &World| {
        let entity = world.entity(level).expect("alive");
        world
            .get::<Transform>(entity)
            .expect("placed")
            .translation
            .y
    };
    let write = |y: f64, later: u64| {
        let mut world = load_transforms(&fs::read_to_string(&path).expect("read"));
        let entity = world.entity(level).expect("alive");
        world
            .get_mut::<Transform>(entity)
            .expect("placed")
            .translation
            .y = y;
        save(&path, &world.save_scene(&[entity]).expect("saved"), later);
    };
    write(1.0, 1);
    look_now(&mut cx, &mut stack);
    assert_eq!((x(cx.world(), level), y(cx.world())), (5.0, 1.0));
    assert_eq!((x(keeping(&cx), level), y(keeping(&cx))), (5.0, 1.0));
    change(&mut cx, "scenes/main.ron");
    write(2.0, 2);
    look_now(&mut cx, &mut stack);
    change(&mut cx, "scenes/level.ron");
    assert_eq!((x(cx.world(), level), y(cx.world())), (5.0, 2.0));
    write(3.0, 3);
    look_now(&mut cx, &mut stack);
    assert_eq!((x(cx.world(), level), y(cx.world())), (5.0, 3.0));
    stack.stop(&mut cx);
    write(4.0, 4);
    look_now(&mut cx, &mut stack);
    assert_eq!(y(&cx.dev.kept[0].world), 4.0);
    open_scene::save(&mut cx, None, false).expect("saved");
    let saved = load_transforms(&fs::read_to_string(&path).expect("read"));
    assert_eq!((x(&saved, level), y(&saved)), (5.0, 4.0));

    stack.play(&mut cx, 0);
    let text = fs::read_to_string(&path).expect("read");
    let typed = text.replace("Transform:", "Engine: (power: 1.0, gears: 2), Transform:");
    save(&path, &typed, 5);
    look_now(&mut cx, &mut stack);
    let file = snapshot_file(&cx);
    let file = Snapshot::parse(file, "kept".to_owned(), "Tested").expect("read");
    let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
    let types = cx.world_mut().register::<builds::was::Engine>();
    types.expect("registered");
    let mut stack = Stack::default();
    stack.restore(&mut cx, &file, true).expect("restored");
    look_now(&mut cx, &mut stack);
    let kept = &cx.dev.kept[0].world;
    let level = kept.entity(level).expect("alive");
    assert!(kept.get::<builds::was::Engine>(level).is_some());
}

/// The watch may read one of the run's saves and hand it over only after the next. It then takes
/// nothing back in the open scene, a cell or a kept scene. What someone else saved since applies.
#[test]
fn a_read_from_before_the_run_s_last_save_takes_nothing_back() {
    let late = |cx: &mut Context, stack: &mut Stack, file: &str, id: EntityId| {
        let path = crate::scene_files::path_of(cx.asset_root(), file);
        let mut saved = |cx: &mut Context, x: f32| {
            apply(cx, stack, "gg", vec![set_x(id, x)]);
            open_scene::save(cx, None, false).expect("saved");
            // A read begun as the save wrote is older than it too.
            let wrote = fs::metadata(&path).and_then(|file| file.modified());
            let cached = &cx.scene.scenes.cached;
            let cached = cached.iter().find(|cached| cached.author == file);
            assert!(cached.expect("watched").dev.read_at >= wrote.expect("stamped"));
            fs::read_to_string(&path).expect("read")
        };
        let first = saved(cx, 12.0);
        let began = SystemTime::now();
        let last = saved(cx, 13.0);
        let theirs = last.replace("(13.0,", "(17.0,");
        assert_ne!(last, theirs);
        for (now, x_now) in [(last, 13.0), (theirs, 17.0)] {
            save(&path, &now, 1);
            cx.take_scene_read(file.to_owned(), Ok(first.as_str().into()), began);
            sync_watch(cx, stack);
            assert_eq!(x(cx.world(), id), x_now, "{file}");
        }
    };
    let dir = Scratch::new("scene-files-late-read");
    world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("loaded");
    bring_cells_in(&mut cx);
    look_now(&mut cx, &mut stack);
    let own = EntityId::new(OWN).expect("an ID");
    late(&mut cx, &mut stack, "scenes/main.ron", own);
    late(&mut cx, &mut stack, "scenes/cells/1_0_0.ron", id_of(1));

    let dir = Scratch::new("scene-files-late-read-kept");
    let (mut cx, mut stack, _, [level]) = playing_levels(&dir, ["level"]);
    change(&mut cx, "scenes/level.ron");
    late(&mut cx, &mut stack, "scenes/level.ron", level);
    assert_eq!(x(keeping(&cx), level), 17.0);
}

/// The file of a snapshot of `cx`'s run, as a restart writes it.
fn snapshot_file(cx: &Context) -> Vec<u8> {
    let edited = cx.dev.edited.as_ref();
    let run = edited.map_or(Run::Playing, |edited| Run::Held {
        world: Box::new(edited.world.clone()),
        scenes: edited.scenes.clone(),
        open: edited.open.clone(),
        ticks: 0,
    });
    let of = snapshot::Of {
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
    let kept: Vec<_> = cx.dev.kept.iter().map(|kept| kept.copied(true)).collect();
    let history = snapshot::History::take(cx, cx.world(), &run);
    let refused = cx.dev.refused_prefabs.iter();
    let refused: Vec<_> = refused.map(|refused| refused.prefab).collect();
    let playback = snapshot::Playback {
        history: history.as_ref(),
        kept: &kept,
        edited_cached: edited.map_or(&[], |edited| &edited.cached),
        refused: &refused,
        ..snapshot::Playback::default()
    };
    snapshot::write_paused(&of, &run, playback, "Tested", &[], 3).expect("written")
}

/// Edits stay unsaved after a save of their scene's file from outside, which clears its mark, until
/// a save writes them. What the game changed alone is no edit.
#[test]
fn edits_that_a_save_from_outside_lacks_stay_unsaved() {
    let dir = Scratch::new("scene-files-unsaved-edits");
    let (mut cx, mut stack, main) = playing(&dir);
    let game = cx.dev.edited.as_mut().expect("a copy plays");
    let entity = game.world.entity(main).expect("alive");
    let at = game.world.get_mut::<Transform>(entity).expect("placed");
    at.translation.y = 3.0;
    cx.scene.scenes.changed();
    assert!(unsaved(&mut cx, 0) && !unsaved_edits(&mut cx, 0));
    apply(&mut cx, &mut stack, "gg", vec![set_x(main, 5.0)]);
    assert!(unsaved_edits(&mut cx, 0));
    let path = dir.0.join("scenes/main.ron");
    let mut outside = load_transforms(&fs::read_to_string(&path).expect("read"));
    let more = outside.spawn(Transform::IDENTITY);
    let more = [outside.entity(main).expect("alive"), more];
    save(&path, &outside.save_scene(&more).expect("saved"), 2);
    look_now(&mut cx, &mut stack);
    let edited = cx.dev.edited.as_ref().expect("a copy plays");
    assert_eq!((edited.open.edited, x(&edited.world, main)), (false, 5.0));
    assert!(unsaved_edits(&mut cx, 0));
    open_scene::save(&mut cx, None, false).expect("saved");
    assert!(!unsaved_edits(&mut cx, 0));
}

/// A scene whose file no longer loads holds what only a save keeps, though nobody edited it. So does
/// a cell, and the world that a restart brings back.
///
/// - It's so once a prefab's file drops the part that something in the scene is under, or another
///   prefab is saved in its place, or its file is renamed, or a script drops the field that
///   something sets.
/// - A copy that changes back to the scene plays it as edited. Where only a cell's file no longer
///   loads, it plays the scene's own, as a shipped game does.
/// - Until then a snapshot compares nothing, because that takes long in a large scene.
#[test]
fn a_scene_whose_file_no_longer_loads_counts_as_unsaved_edits() {
    let less = prefab(&[(0xa1, None), (0xb4, Some(0xa1))]);
    let drop_part = |cx: &mut Context, dir: &Scratch, name: &str| {
        assert!(!unsaved_edits(cx, 0) && cx.scene.scenes.dev.unsaved.is_none());
        let file = dir.0.join(name);
        let lamp = cx.world().assets().prefab(name).expect("loaded");
        save(&file, &less, 2);
        cx.reload_prefab(lamp, &file, less.clone(), false);
        assert!(unsaved_edits(cx, 0) && unsaved_edits(cx, 1));
    };
    let saved = |cx: &mut Context| {
        open_scene::save(cx, None, false).expect("saved");
        assert!(!unsaved_edits(cx, 0));
    };
    let (dir, _, mut cx, mut stack) = lamps("dropped-part", &lamp_scene("a.prefab", ""));
    stack.play(&mut cx, 0);
    drop_part(&mut cx, &dir, "a.prefab");
    change(&mut cx, "scenes/main.ron");
    let under = EntityId::new(0x11).expect("an ID");
    assert!(cx.world().entity(under).is_some());
    let file = Snapshot::parse(snapshot_file(&cx), "kept".to_owned(), "Tested").expect("read");
    let mut again = Context::seeded(6).project(&dir.0).expect("the project");
    let restored = Stack::default().restore(&mut again, &file, true);
    restored.expect("restored");
    assert!(unsaved_edits(&mut again, 0));
    saved(&mut cx);
    started(&dir.0);

    let (_dir, _, mut cx, _) = lamps("dropped-prefab", &lamp_scene("a.prefab", ""));
    cx.add_saved_prefab("a.prefab", "a.prefab", less.clone());
    assert!(unsaved_edits(&mut cx, 0));

    let (dir, _, mut cx, mut stack) = lamps("renamed-prefab", &lamp_scene("a.prefab", ""));
    stack.play(&mut cx, 0);
    write_id(&dir.0, "a.prefab", 0xf1);
    cx.scan_assets(true);
    assert!(!unsaved_edits(&mut cx, 0));
    rename(&dir.0, "a.prefab", "moved.prefab");
    cx.scan_assets(true);
    assert!(unsaved_edits(&mut cx, 0));
    change(&mut cx, "scenes/main.ron");
    assert!(cx.world().entity(under).is_some());
    saved(&mut cx);
    started(&dir.0);

    let dir = Scratch::new("dropped-part-cell");
    let cell = world_project(&dir.0).join("cells/2_0_0.ron");
    let lamp = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
    save(&dir.0.join("lamp.prefab"), &lamp, 0);
    let at = "Transform: (translation: (25.0, 0.0, 0.0))";
    let under = part(0x30, 0xb2);
    let more = format!(
        "\"0000000000000030\": (PrefabRoot: (\"lamp.prefab\"), {at}),\n\
         \"0000000000000031\": (Parent: (\"{under}\"), {at}),\n}},\n)"
    );
    let text = cells_scene(&[(id_of(2).get(), 25.0)]);
    save(&cell, &text.replace("    },\n)", &more), 0);
    let mut cx = started(&dir.0);
    bring_cells_in(&mut cx);
    // As a layer's attach changes the scene, which is no edit.
    let own = EntityId::new(OWN).expect("an ID");
    let placed = cx.world().entity(own).expect("alive");
    let placed = cx.world_mut().get_mut::<Transform>(placed);
    placed.expect("placed").translation.x = 7.0;
    Stack::default().play(&mut cx, 0);
    drop_part(&mut cx, &dir, "lamp.prefab");
    change(&mut cx, "scenes/main.ron");
    assert_eq!(x(cx.world(), own), 100.0);
    saved(&mut cx);

    let dir = Scratch::new("dropped-field");
    project(&dir.0, 0);
    let declares = |field: &str| format!("return gg.declare(\"Spin\", {{ {field} = 1 }})\n");
    save(&dir.0.join("spin.luau"), &declares("speed"), 0);
    let scene = "(entities: {\"0000000000000010\": (Spin: (speed: 2.0))})\n";
    save(&dir.0.join("scenes/main.ron"), scene, 0);
    let mut cx = Context::seeded(2).project(&dir.0).expect("the project");
    let mut scripts = crate::Scripts::new().expect("a VM");
    scripts.load(&mut cx, "spin.luau").expect("declared");
    cx.load_start_scene().expect("loaded");
    assert!(!unsaved_edits(&mut cx, 0));
    let script = Edit::Script {
        path: "spin.luau".to_owned(),
        text: declares("turn"),
    };
    cx.apply_edit(script).expect("reloaded");
    assert!(unsaved_edits(&mut cx, 0));
    saved(&mut cx);
}

/// A restart from a snapshot keeps the scenes edited in play, unsaved, and undoes their edits in
/// both worlds.
#[test]
fn a_restart_keeps_the_scenes_edited_in_play() {
    let dir = Scratch::new("scene-files-through-restart");
    let (mut cx, mut stack, _, [level]) = playing_levels(&dir, ["level"]);
    change(&mut cx, "scenes/level.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(level, 5.0)]);
    let made = apply(&mut cx, &mut stack, "gg", vec![create()])[0];
    apply(&mut cx, &mut stack, "gg", vec![set_x(level, 6.0)]);
    let file = snapshot_file(&cx);
    assert!(
        Snapshot::sent(file.clone(), "sent".to_owned(), "Tested").is_err(),
        "no run sends another its unsaved edits"
    );
    let file = Snapshot::parse(file, "kept".to_owned(), "Tested").expect("read");
    let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
    let mut stack = Stack::default();
    stack.restore(&mut cx, &file, true).expect("restored");
    assert_eq!(kept_unsaved(&mut cx), ["scenes/level.ron"]);
    let both = |cx: &Context| (x(cx.world(), level), x(keeping(cx), level));
    assert_eq!(both(&cx), (6.0, 6.0));
    client(&mut cx, &mut stack, step("gg", true));
    assert!(stack.take_not_kept().is_none());
    assert_eq!(both(&cx), (5.0, 5.0));
    stack.stop(&mut cx);
    open_scene::save(&mut cx, None, false).expect("saved");
    let text = fs::read_to_string(dir.0.join("scenes/level.ron")).expect("read");
    let saved = load_transforms(&text);
    assert_eq!(x(&saved, level), 5.0);
    assert!(saved.entity(made).is_some());
}

/// Scene files saved long before a restart, which its snapshot doesn't hold, apply after it: one
/// saved since the snapshot, and the open scene's, refused for a type the build lacked while the
/// copy played another scene.
#[test]
fn files_saved_before_a_restart_apply_after_it() {
    use std::time::Instant;

    let dir = Scratch::new("scene-files-saved-before-restart");
    let (mut cx, mut stack, main, [first]) = playing_levels(&dir, ["first"]);
    let [main_file, first_file] = ["main", "first"].map(|name| {
        let path = dir.0.join(format!("scenes/{name}.ron"));
        (path.clone(), fs::read_to_string(path).expect("read"))
    });
    change(&mut cx, "scenes/first.ron");
    let typed = "Engine: (power: 1.0, gears: 2), Transform:";
    let typed = main_file.1.replace("Transform:", typed);
    save(&main_file.0, &typed, 2);
    look_now(&mut cx, &mut stack);
    let refused = cx.dev.reload.as_ref().expect("a refusal");
    assert_eq!(refused.error.as_deref(), Some("reflect.unknown_type"));
    let file = snapshot_file(&cx);
    let mut world = load_transforms(&first_file.1);
    let entity = world.entity(first).expect("alive");
    world
        .get_mut::<Transform>(entity)
        .expect("placed")
        .translation
        .x = 4.0;
    let moved = world.save_scene(&[entity]).expect("saved");
    for (path, text) in [(&main_file.0, &typed), (&first_file.0, &moved)] {
        fs::write(path, text).expect("written");
        let file = File::options().write(true).open(path).expect("opened");
        let long_ago = SystemTime::now() - Duration::from_secs(60);
        file.set_modified(long_ago).expect("stamped");
    }

    let file = Snapshot::parse(file, "kept".to_owned(), "Tested").expect("read");
    let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
    let types = cx.world_mut().register::<builds::was::Engine>();
    types.expect("registered");
    cx.start_assets(true, false);
    let mut stack = Stack::default();
    stack.restore(&mut cx, &file, true).expect("restored");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.take_reloaded(false);
        sync_watch(&mut cx, &mut stack);
        let edited = held(&cx);
        let entity = edited.entity(main).expect("alive");
        let typed = edited.get::<builds::was::Engine>(entity).is_some();
        if typed && x(cx.world(), first) == 4.0 {
            break;
        }
        assert!(Instant::now() < deadline, "typed: {typed}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Scene files saved with a field renamed as its build renames it apply after the restart, though
/// the files as last applied no longer load. They change only what the files change: unsaved edits
/// stay, in the open scene and in one kept, and undo. So does what the copy played.
#[test]
fn a_file_saved_with_a_field_renamed_keeps_unsaved_edits_after_the_restart() {
    let dir = Scratch::new("scene-files-renamed-field");
    let (mut cx, mut stack, main, [level]) = playing_levels(&dir, ["level"]);
    let register = |cx: &mut Context| cx.world_mut().register::<builds::was::Engine>().map(drop);
    register(&mut cx).expect("registered");
    let edited = cx.in_edited(register).expect("a copy plays");
    edited.expect("registered");
    let write = |engine: &str, later: u64| {
        for name in ["main", "level"] {
            let path = dir.0.join(format!("scenes/{name}.ron"));
            let text = fs::read_to_string(&path).expect("read");
            let rest = &text[text.find("Transform:").expect("placed")..];
            let head = &text[..text.find("Engine:").unwrap_or(text.len() - rest.len())];
            save(&path, &format!("{head}Engine: ({engine}), {rest}"), later);
        }
    };
    write("power: 1.0, gears: 2", 1);
    look_now(&mut cx, &mut stack);
    apply(&mut cx, &mut stack, "gg", vec![set_x(main, 5.0)]);
    change(&mut cx, "scenes/level.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(level, 6.0)]);
    let played = cx.world().entity(level).expect("alive");
    let played = cx.world_mut().get_mut::<Transform>(played);
    played.expect("placed").translation.y = 9.0;
    write("power: 3.0, cogs: 4", 2);

    let file = Snapshot::parse(snapshot_file(&cx), "kept".to_owned(), "Tested").expect("read");
    let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
    let types = cx.world_mut().register::<builds::now::Engine>();
    types.expect("registered");
    let mut stack = Stack::default();
    stack.restore(&mut cx, &file, true).expect("restored");
    look_now(&mut cx, &mut stack);
    assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
    let state = |world: &World, id| {
        let entity = world.entity(id).expect("alive");
        let engine = world.get::<builds::now::Engine>(entity).expect("one");
        let at = world.get::<Transform>(entity).expect("placed").translation;
        (engine.power, engine.cogs, at.x, at.y)
    };
    assert_eq!(state(held(&cx), main), (3.0, 4, 5.0, 0.0));
    assert_eq!(state(keeping(&cx), level), (3.0, 4, 6.0, 0.0));
    assert_eq!(state(cx.world(), level), (3.0, 4, 6.0, 9.0));
    assert!(unsaved(&mut cx, 0));
    assert_eq!(kept_unsaved(&mut cx), ["scenes/level.ron"]);
    client(&mut cx, &mut stack, step("gg", true));
    assert!(stack.take_not_kept().is_none());
    assert_eq!(state(keeping(&cx), level), (3.0, 4, 0.0, 0.0));
    stack.stop(&mut cx);
    client(&mut cx, &mut stack, step("gg", true));
    assert_eq!(state(cx.world(), main), (3.0, 4, 0.0, 0.0));
}

/// Two authors undo deletions in a scene edited in play after a restart, as the copy plays and once
/// the scene is opened, though its entities are then in other slots.
///
/// - What was deleted comes back under its parent, and what named it does again.
/// - Neither author takes back what the other set since.
/// - An edit the restart lost goes from the scene's log too, so the undos before it pass.
/// - A save writes what came back.
#[test]
fn deletions_in_a_scene_edited_in_play_undo_after_a_restart_and_an_open() {
    use crate::CameraFollow;

    let dir = Scratch::new("scene-files-through-deletions");
    let (mut cx, mut stack, _, [level]) = playing_levels(&dir, ["level"]);
    let types = cx.world_mut().register::<builds::was::Engine>();
    types.expect("registered");
    change(&mut cx, "scenes/level.ron");
    let parent = apply(&mut cx, &mut stack, "gg", vec![create()])[0];
    let mut under = create();
    if let Operation::Create { parent: up, .. } = &mut under {
        *up = Some(parent);
    }
    let child = apply(&mut cx, &mut stack, "gg", vec![under])[0];
    let add = |component: &str, value| Operation::Add {
        entity: parent,
        component: component.to_owned().into(),
        value,
    };
    let follow = CameraFollow {
        target: cx.world().entity(child),
        ..CameraFollow::default()
    };
    let gears = builds::was::Engine {
        power: 1.0,
        gears: 1,
    };
    let remove = Operation::Remove {
        entity: parent,
        component: "Engine".into(),
    };
    let delete = |entity| vec![Operation::Delete { entity }];
    for (author, operations) in [
        ("gg", vec![add("CameraFollow", follow.to_value())]),
        ("other", delete(level)),
        ("other", vec![set_x(child, 1.0)]),
        ("other", vec![add("Engine", gears.to_value()), remove]),
        ("gg", vec![set_x(child, 2.0)]),
        ("gg", delete(child)),
    ] {
        apply(&mut cx, &mut stack, author, operations);
    }
    let file = snapshot_file(&cx);
    // Whether `level` lives, and `child`'s place if it does, under its parent, which names it.
    let state = |world: &World| {
        let child = world.entity(child).map(|entity| {
            let up = world.entity(parent).expect("alive");
            assert_eq!(world.parent(entity).expect("alive"), Some(up));
            let follow = world.get::<CameraFollow>(up).expect("kept");
            assert_eq!(follow.target, Some(entity));
            x(world, child)
        });
        (world.entity(level).is_some(), child)
    };
    for opened in [false, true] {
        let file = Snapshot::parse(file.clone(), "kept".to_owned(), "Tested").expect("read");
        let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
        let mut stack = Stack::default();
        stack.restore(&mut cx, &file, true).expect("restored");
        let path = dir.0.join("scenes/level.ron");
        if opened {
            stack.stop(&mut cx);
            let file = (path.clone(), "scenes/level.ron".to_owned());
            let opening = check_open(&mut cx, file, 0, false).expect("opens");
            open(&mut cx, &mut stack, opening).expect("opened");
        }
        let check = |cx: &Context, expected| {
            assert_eq!(state(cx.world()), expected);
            if !opened {
                assert_eq!(state(keeping(cx)), expected);
            }
        };
        check(&cx, (false, None));
        for (author, refused, expected) in [
            ("gg", None, (false, Some(2.0))),
            ("other", Some("ops.lost"), (false, Some(2.0))),
            ("other", Some("ops.overwrites"), (false, Some(2.0))),
            ("gg", None, (false, Some(1.0))),
            ("other", None, (false, Some(0.0))),
            ("other", None, (true, Some(0.0))),
        ] {
            let Offered::Now(done) = stack.offer(&mut cx, step(author, true), false) else {
                panic!("applied now, outside a lockstep session");
            };
            let code = done.err().map(|error| error.code().as_str());
            assert_eq!(code, refused, "{author}'s undo to {expected:?}");
            assert!(stack.take_not_kept().is_none());
            check(&cx, expected);
        }
        if opened {
            open_scene::save(&mut cx, None, false).expect("saved");
            let text = fs::read_to_string(path).expect("read");
            assert_eq!(World::scene_ids(&text).expect("ids").len(), 3, "{text}");
        }
    }
}

/// A component as one build has it, and as the next does, a field renamed.
mod builds {
    pub(super) mod was {
        #[derive(Clone, crate::Component)]
        pub(crate) struct Engine {
            pub(crate) power: f64,
            pub(crate) gears: u32,
        }

        #[derive(Clone, crate::Component)]
        pub(crate) struct Tank {
            fuel: Fuel,
        }

        #[derive(Clone, crate::Reflect)]
        enum Fuel {
            Oil,
            Coal,
        }
    }

    pub(super) mod now {
        #[derive(Clone, crate::Component)]
        pub(crate) struct Engine {
            pub(crate) power: f64,
            pub(crate) cogs: u32,
        }

        #[derive(Clone, crate::Component)]
        pub(crate) struct Tank {
            pub(crate) fuel: Fuel,
        }

        #[derive(Clone, Debug, PartialEq, crate::Reflect)]
        pub(crate) enum Fuel {
            Oil,
            Steam,
        }
    }
}

/// A restart with a build that took a field away keeps the edits of a scene that names the field,
/// without it. It keeps them too while a prefab the scene links names the field, so that the scene
/// neither loads nor saves.
#[test]
fn a_scene_edited_in_play_outlasts_a_field_that_a_rebuild_takes_away() {
    let dir = Scratch::new("scene-files-through-rebuilt");
    let (mut cx, mut stack, _, [level]) = playing_levels(&dir, ["level"]);
    let types = cx.world_mut().register::<builds::was::Engine>();
    types.expect("registered");
    change(&mut cx, "scenes/level.ron");
    let made = apply(&mut cx, &mut stack, "gg", vec![create()])[0];
    for (entity, power) in [(level, 80.0), (made, 30.0)] {
        let engine = builds::was::Engine { power, gears: 6 };
        let add = Operation::Add {
            entity,
            component: "Engine".into(),
            value: engine.to_value(),
        };
        apply(&mut cx, &mut stack, "gg", vec![add]);
    }
    let prefab = cx.save_prefab(made, None).expect("saved");
    let link = Operation::Link {
        entity: made,
        prefab: prefab.prefab,
    };
    apply(&mut cx, &mut stack, "gg", vec![link]);
    apply(&mut cx, &mut stack, "gg", vec![set_x(level, 5.0)]);
    let logged = crate::testing::logged();
    let rebuilt = |cx: &Context| {
        let file = Snapshot::parse(snapshot_file(cx), "kept".to_owned(), "Tested").expect("read");
        let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
        let types = cx.world_mut().register::<builds::now::Engine>();
        types.expect("registered");
        let mut stack = Stack::default();
        stack.restore(&mut cx, &file, true).expect("restored");
        assert_eq!(kept_unsaved(&mut cx), ["scenes/level.ron"]);
        assert_eq!(x(keeping(&cx), level), 5.0);
        let engine = keeping(&cx).entity(level).expect("alive");
        let engine = keeping(&cx).get::<builds::now::Engine>(engine);
        assert_eq!(engine.expect("kept").power, 80.0);
        cx
    };
    let mut cx = rebuilt(&cx);
    let changed = logged.codes.try_iter();
    assert!(changed.into_iter().any(|code| code == "snapshot.changed"));
    open_scene::save(&mut cx, None, false).expect_err("its prefab names the field");
    let path = dir.0.join(&prefab.path);
    let text = fs::read_to_string(&path).expect("read");
    let lines = text.lines().filter(|line| !line.contains("gears"));
    fs::write(&path, lines.collect::<Vec<_>>().join("\n")).expect("written");
    let mut cx = rebuilt(&cx);
    open_scene::save(&mut cx, None, false).expect("saved");
    let text = fs::read_to_string(dir.0.join("scenes/level.ron")).expect("read");
    assert!(text.contains("80.0") && !text.contains("gears"), "{text}");
}

/// A restart whose prefabs' files changed since its snapshot has the instances take what changed,
/// in every world it keeps, as a running game does. So does one an undo then puts back.
///
/// - The build may lack a type or a field that the old text names, and have a type the new names.
/// - What an instance changed stays its own, and a save writes only that.
/// - A text that doesn't load leaves its instances as they were, and is warned of.
#[test]
fn a_restart_has_instances_take_what_changed_in_their_prefabs() {
    #[derive(Clone, crate::Component)]
    struct Shield {
        strength: f64,
    }

    let dir = Scratch::new("scene-files-through-prefabs");
    let engine = |engine: &str, more: &str| {
        format!("(entities: {{\"00000000000000a1\": (Engine: ({engine}), Transform: (){more})}})\n")
    };
    let scene = |ids: [u64; 2]| {
        let of = |id: u64, prefab: &str| {
            format!("\"{id:016x}\": (PrefabRoot: (\"{prefab}\"), Transform: ())")
        };
        format!(
            "(entities: {{{}, {}}})\n",
            of(ids[0], "a.prefab"),
            of(ids[1], "b.prefab")
        )
    };
    project(&dir.0, 1);
    let [a, b] = ["a.prefab", "b.prefab"].map(|name| dir.0.join(name));
    for (prefab, more) in [(&a, ", Tank: (fuel: Coal)"), (&b, "")] {
        save(prefab, &engine("power: 3.0, gears: 6", more), 0);
    }
    let scenes = |at| {
        save(&dir.0.join("scenes/main.ron"), &scene([0x10, 0x11]), at);
        save(&dir.0.join("scenes/level.ron"), &scene([0x20, 0x21]), at);
    };
    scenes(0);
    let mut cx = Context::seeded(2)
        .project(&dir.0)
        .expect("the project reads");
    let types = cx.world_mut().register::<builds::was::Engine>();
    types.expect("registered");
    let types = cx.world_mut().register::<builds::was::Tank>();
    types.expect("registered");
    cx.load_start_scene().expect("loaded");
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    stack.play(&mut cx, 0);
    let id = |id| EntityId::new(id).expect("not zero");
    apply(&mut cx, &mut stack, "gg", vec![set_x(id(0x10), 7.0)]);
    change(&mut cx, "scenes/level.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(id(0x20), 8.0)]);
    let own = Operation::Set {
        entity: id(0x21),
        component: "Engine".into(),
        path: "power".to_owned(),
        value: Value::F64(4.0),
    };
    apply(&mut cx, &mut stack, "gg", vec![own]);
    let entity = id(0x20);
    apply(
        &mut cx,
        &mut stack,
        "gg",
        vec![Operation::Delete { entity }],
    );
    let file = Snapshot::parse(snapshot_file(&cx), "kept".to_owned(), "Tested").expect("read");

    let now = engine(
        "power: 5.0",
        ", Shield: (strength: 2.0), Tank: (fuel: Steam)",
    );
    save(&a, &now, 2);
    save(&b, &engine("power: 6.0", ""), 2);
    let restored = || {
        let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
        let types = cx.world_mut().register::<builds::now::Engine>();
        types.expect("registered");
        let types = cx.world_mut().register::<builds::now::Tank>();
        types.expect("registered");
        cx.world_mut().register::<Shield>().expect("registered");
        let mut stack = Stack::default();
        stack.restore(&mut cx, &file, true).expect("restored");
        client(&mut cx, &mut stack, step("gg", true));
        assert!(stack.take_not_kept().is_none());
        cx
    };
    let engines = |cx: &Context| {
        let of = |world: &World, entity: u64| {
            let entity = world.entity(id(entity)).expect("alive");
            let engine = world.get::<builds::now::Engine>(entity).expect("an engine");
            let shield = world.get::<Shield>(entity).map(|shield| shield.strength);
            let tank = world.get::<builds::now::Tank>(entity);
            (engine.power, shield, tank.map(|tank| tank.fuel.clone()))
        };
        let level = keeping(cx);
        [
            of(held(cx), 0x10),
            of(held(cx), 0x11),
            of(cx.world(), 0x20),
            of(cx.world(), 0x21),
            of(level, 0x20),
            of(level, 0x21),
        ]
    };
    let (other, own) = ((6.0, None, None), (4.0, None, None));
    let all = |a: &(f64, Option<f64>, Option<builds::now::Fuel>)| {
        [a, &other, a, &own, a, &own].map(Clone::clone)
    };
    let taken = all(&(5.0, Some(2.0), Some(builds::now::Fuel::Steam)));
    let saves_only_its_own = |cx: &mut Context| {
        open_scene::save(cx, None, false).expect("saved");
        for (scene, own) in [("main", None), ("level", Some("power: 4.0"))] {
            let text = fs::read_to_string(dir.0.join(format!("scenes/{scene}.ron")));
            let text = text.expect("read");
            assert!(!text.contains("Shield") && !text.contains("3.0"), "{text}");
            assert!(!text.contains("Tank"), "{text}");
            assert_eq!(text.contains("Engine"), own.is_some(), "{text}");
            assert!(own.is_none_or(|own| text.contains(own)), "{text}");
        }
    };
    let mut cx = restored();
    assert_eq!(engines(&cx), taken);
    saves_only_its_own(&mut cx);

    // Neither text of the first prefab's loads in this build, until its file is saved again.
    scenes(4);
    save(&a, &engine("power: 5.0", ", Unknown: ()"), 4);
    let logged = crate::testing::logged();
    let mut cx = restored();
    let was = all(&(3.0, None, Some(builds::now::Fuel::Oil)));
    assert_eq!(engines(&cx), was);
    assert!(
        logged
            .codes
            .try_iter()
            .any(|code| code == "reflect.unknown_type")
    );
    open_scene::save(&mut cx, None, false).expect_err("its prefab doesn't load");
    let prefab = cx.world().assets().prefab("a.prefab").expect("loaded");
    cx.reload_prefab(prefab, &a, now, false);
    assert_eq!(engines(&cx), taken);
    saves_only_its_own(&mut cx);
}

/// A snapshot holds the text of each prefab that instances link, and of no other whose file loads.
///
/// They are the instances of the world that plays, of what its cells gone out keep, of the world as
/// edited, of a scene edited in play, and of what an undo puts back, and those of the prefabs that
/// these link.
#[test]
fn a_snapshot_holds_the_prefabs_that_instances_link() {
    use crate::cells::{Cell, WorldCellsInternal};
    use gg_core::math::IVec3;
    let id = |n: u64| EntityId::new(n).expect("not zero");
    let of = |n: u64, prefab: &str| {
        format!("\"{n:016x}\": (PrefabRoot: (\"{prefab}.prefab\"), Transform: ()),\n")
    };
    let scene = |entities: String| format!("(entities: {{\n{entities}}})\n");
    let dir = Scratch::new("snapshot-prefabs");
    project(&dir.0, 1);
    for name in ["deleted", "level", "nested", "other", "played"] {
        let text = prefab(&[(0xa1, None)]);
        save(&dir.0.join(format!("{name}.prefab")), &text, 0);
    }
    let nests = "\"00000000000000b2\": (Parent: (\"00000000000000a1\"), PrefabRoot: \
                 (\"nested.prefab\"), Transform: ()),\n})\n";
    let nests = prefab(&[(0xa1, None)]).replace("})\n", nests);
    save(&dir.0.join("edited.prefab"), &nests, 0);
    let main = scene(of(0x10, "edited") + &of(0x11, "deleted"));
    save(&dir.0.join("scenes/main.ron"), &main, 0);
    save(
        &dir.0.join("scenes/level.ron"),
        &scene(of(0x20, "level")),
        0,
    );
    save(&dir.0.join("scenes/last.ron"), &scene(String::new()), 0);
    let (mut cx, mut stack) = (started(&dir.0), Stack::default());
    look_now(&mut cx, &mut stack);
    // Only the prefab that gave it names the one it links.
    let nested = cx.world().entity(part(0x10, 0xb2)).expect("alive");
    cx.world_mut().despawn(nested).expect("alive");
    let names = |cx: &Context| {
        let file = Snapshot::parse(snapshot_file(cx), "kept".to_owned(), "Tested").expect("read");
        let names = file.prefabs.iter().map(|(path, text)| {
            assert_eq!(
                *text,
                fs::read_to_string(dir.0.join(path)).expect("read"),
                "{path}"
            );
            path.trim_end_matches(".prefab").to_owned()
        });
        let mut names: Vec<String> = names.collect();
        names.sort_unstable();
        names
    };
    stack.play(&mut cx, 0);
    let delete = vec![Operation::Delete { entity: id(0x11) }];
    apply(&mut cx, &mut stack, "gg", delete);
    change(&mut cx, "scenes/level.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(id(0x20), 3.0)]);
    change(&mut cx, "scenes/last.ron");
    let other = cx.add_prefab("other", "other.prefab").expect("loads");
    let expected = ["deleted", "edited", "level", "nested"];
    assert_eq!(names(&cx), expected);
    let played = cx.add_prefab("played", "played.prefab").expect("loads");
    let spawned = played.spawn(cx.world_mut(), Transform::IDENTITY);
    let spawned = spawned.expect("spawned");
    assert_eq!(names(&cx), [&expected[..], &["played"]].concat());
    let kept = cx
        .world_mut()
        .keep_cell(Cell(IVec3::ZERO), &[spawned], false);
    assert_eq!(kept.expect("saved"), 1);
    assert_eq!(names(&cx), [&expected[..], &["played"]].concat(), "kept");
    let bad = "(entities: {\"00000000000000a1\": (Unknown: ())})".to_owned();
    cx.reload_prefab(other, &dir.0.join("other.prefab"), bad, false);
    let refused = [&expected[..], &["other", "played"]].concat();
    assert_eq!(names(&cx), refused, "as it was before its file");
}

/// A grid drawn by hand in a prefab, which had shapes before, comes back in its instance as the
/// prefab's file gains a shape and loses it, though no frame shows the grid before that.
#[test]
fn an_instance_s_drawn_grid_outlives_a_shape_its_prefab_had() {
    let grid = |shapes: &str| {
        format!(
            "(entities: {{\"00000000000000a1\": (Transform: (), Sand: (width: 4, height: 2, \
             materials: [(name: \"air\"), (name: \"wood\", motion: Static)], \
             shapes: [{shapes}], made: 5, cells: \"4x2:1*4,0*4\"))}})\n"
        )
    };
    let shape = "(material: \"wood\", form: Rect(x: 0, y: 1, width: 4, height: 1))";
    let dir = Scratch::new("refit-drawn-grid");
    project(&dir.0, 1);
    let at = dir.0.join("a.prefab");
    save(&at, &grid(""), 0);
    let scene = "(entities: {\"0000000000000010\": (PrefabRoot: (\"a.prefab\"), Transform: ())})\n";
    save(&dir.0.join("scenes/main.ron"), scene, 0);
    let (mut cx, mut stack) = (started(&dir.0), Stack::default());
    look_now(&mut cx, &mut stack);
    stack.play(&mut cx, 0);
    let prefab = cx.world().assets().prefab("a.prefab").expect("loaded");
    let cells = |world: &mut World| {
        crate::sand::show(world);
        let root = world.entity(EntityId::new(0x10).expect("an ID"));
        let grid = world
            .get::<crate::Sand>(root.expect("alive"))
            .expect("a grid");
        [0, 1].map(|y| grid.cells.material(0, y).expect("in it"))
    };
    cx.reload_prefab(prefab, &at, grid(shape), false);
    stack.stop(&mut cx);
    assert_eq!(cells(cx.world_mut()), [0, 1], "the shape's");
    cx.reload_prefab(prefab, &at, grid(""), false);
    assert_eq!(cells(cx.world_mut()), [1, 0], "as drawn");
}

/// A prefab saved while a copy plays holds its entities as the scene as edited has them, in the
/// open scene and in one the copy changed to.
///
/// It doesn't hold them as the copy's ticks left them. Its link passes through to that scene.
#[test]
fn a_prefab_saved_while_a_copy_plays_holds_the_scene_as_edited() {
    let dir = Scratch::new("scene-files-through-prefab");
    let (mut cx, mut stack, main, [level]) = playing_levels(&dir, ["level"]);
    for id in [main, level] {
        if id == level {
            change(&mut cx, "scenes/level.ron");
        }
        let child = Operation::Create {
            entity: None,
            parent: Some(id),
            components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
        };
        let made = apply(&mut cx, &mut stack, "gg", vec![child]);
        let [child] = made[..] else {
            panic!("one made: {made:?}");
        };
        apply(&mut cx, &mut stack, "gg", vec![set_x(child, 2.0)]);
        // As the copy's ticks might.
        let ticks = Edit::Apply {
            author: "ticks".to_owned(),
            operations: vec![set_x(child, 9.0)],
        };
        cx.apply_edit(ticks).expect("set");
        let saved = cx.save_prefab(id, None).expect("saved");
        let text = fs::read_to_string(dir.0.join(&saved.path)).expect("written");
        assert!(text.contains("2.0") && !text.contains("9.0"), "{text}");
        let link = Operation::Link {
            entity: id,
            prefab: saved.prefab,
        };
        apply(&mut cx, &mut stack, "gg", vec![link]);
        apply(&mut cx, &mut stack, "gg", vec![set_x(child, 3.0)]);
        assert!(stack.take_not_kept().is_none());
        for world in [cx.world(), keeping(&cx)] {
            let root = world.entity(id).expect("alive");
            assert!(world.get::<crate::PrefabRoot>(root).is_some(), "linked");
            assert_eq!(x(world, child), 3.0, "the instance's own");
        }
    }
}

/// A prefab the playing copy can't link, for what play took from its entities, writes no file.
#[test]
fn a_prefab_the_playing_copy_cant_link_is_not_saved() {
    let dir = Scratch::new("scene-files-through-unlinkable");
    let (mut cx, mut stack, main) = playing(&dir);
    let child = Operation::Create {
        entity: None,
        parent: Some(main),
        components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
    };
    let child = apply(&mut cx, &mut stack, "gg", vec![child])[0];
    // As the copy's ticks might.
    let taken = cx.world().entity(child).expect("alive");
    cx.world_mut().despawn(taken).expect("alive");
    let refused = cx.save_prefab(main, None).err().expect("refused");
    assert_eq!(refused.code(), "ecs.prefab_missing", "{refused}");
    let says = format!(
        "play has changed what a prefab of entity {main} would hold, so stop \
         the game to save it: the prefab saved gives entity {child}, which isn't there"
    );
    assert_eq!(refused.to_string(), says);
    assert!(!dir.0.join("prefabs").exists(), "nothing written");
    stack.stop(&mut cx);
    cx.save_prefab(main, None).expect("saved as edited");
}

/// An author's edits as a session the playing copy's game hosts goes on are kept, the joiner's
/// too, and a save writes them. An edit of the copy alone stays out, and what the world as edited
/// refuses is answered.
#[test]
fn edits_as_a_playing_copy_hosts_a_session_are_kept() {
    let dir = Scratch::new("scene-files-through-hosted");
    let (mut cx, mut stack, main) = playing(&dir);
    let net = Net::Host(crate::args::Listen::at("127.0.0.1:0"));
    let code = crate::net::TESTED;
    stack.lockstep(Lockstep::start(&net, code, "Tested", crate::net::BUILD, &[]).expect("hosting"));
    let spawned = cx.world_mut().spawn(Transform::IDENTITY);
    let spawned = cx.world().id(spawned).expect("alive");
    let offered =
        [(main, 3.0, false), (main, 4.0, true), (spawned, 5.0, false)].map(|(id, x, play)| {
            let author = "gg".to_owned();
            let operations = vec![set_x(id, x)];
            match stack.offer(&mut cx, Edit::Apply { author, operations }, play) {
                Offered::Later(ticket) => ticket,
                Offered::Now(_) => panic!("applied at a tick, in a lockstep session"),
            }
        });
    for number in 0..=DELAY {
        assert!(stack.tick(&mut cx, Tick { number }), "{number}");
    }
    assert_eq!((x(cx.world(), main), x(cx.world(), spawned)), (4.0, 5.0));
    assert_eq!(x(held(&cx), main), 3.0);
    let not_kept = offered.map(|ticket| {
        let (_, done) = stack.offered(ticket).expect("its tick ran");
        done.expect("applied");
        stack.take_not_kept().map(|error| error.code().as_str())
    });
    assert_eq!(not_kept, [None, None, Some("play.not_kept")]);
    open_scene::save(&mut cx, None, true).expect("saved");
    let text = fs::read_to_string(dir.0.join("scenes/main.ron")).expect("read");
    assert_eq!(x(&load_transforms(&text), main), 3.0);

    // The save sets back nothing of what the copy did since, and the edits still undo.
    look_now(&mut cx, &mut stack);
    for number in (DELAY + 1)..=(2 * DELAY + 1) {
        assert!(stack.tick(&mut cx, Tick { number }), "{number}");
    }
    let applied = [
        &cx.scene.scenes.files,
        &cx.dev.edited.as_ref().expect("a copy plays").scenes,
    ];
    assert!(applied.iter().all(|files| *files[0].text == *text));
    assert_eq!((x(cx.world(), main), x(held(&cx), main)), (4.0, 3.0));
    assert_eq!(authors(&cx), ["gg"], "no edit of the file's");
    assert!(!open_scene::unsaved(&mut cx, 0));
}

/// Has `stack`'s run host a session.
fn host(stack: &mut Stack) {
    stack.lockstep(hosting());
}

fn hosting() -> Lockstep {
    let net = Net::Host(crate::args::Listen::at("127.0.0.1:0"));
    let code = crate::net::TESTED;
    Lockstep::start(&net, code, "Tested", crate::net::BUILD, &[]).expect("hosting")
}

/// Offers `operation` as an edit of `gg`'s in `stack`'s session, and runs the ticks from `from` that
/// apply it.
fn offered(cx: &mut Context, stack: &mut Stack, operation: Operation, from: u64) {
    let edit = Edit::Apply {
        author: "gg".to_owned(),
        operations: vec![operation],
    };
    let Offered::Later(ticket) = stack.offer(cx, edit, false) else {
        panic!("applied at a tick, in a lockstep session");
    };
    for number in from..=from + DELAY {
        assert!(stack.tick(cx, Tick { number }), "{number}");
    }
    let (_, done) = stack.offered(ticket).expect("its tick ran");
    done.expect("applied");
    assert!(stack.take_not_kept().is_none());
}

/// A run, a session's host if it was, restarted from a snapshot of it: in place, or as a process of
/// its own. Its layers are gone, as it has none. Its files are watched, as the tool API's are.
fn restarted(
    dir: &Scratch,
    (mut cx, mut stack): (Context, Stack),
    in_place: bool,
) -> (Context, Stack) {
    let file = Snapshot::parse(snapshot_file(&cx), "kept".to_owned(), "Tested").expect("read");
    if in_place {
        crate::restart::Restart::tear_down(&mut stack, &mut cx);
        stack.take_layers(Stack::default());
    } else {
        let hosts = stack.is_peer();
        stack = Stack::default();
        if hosts {
            host(&mut stack);
        }
    }
    let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    stack.restore(&mut cx, &file, true).expect("restored");
    (cx, stack)
}

/// Instances of a prefab whose file was deleted keep what they hold once another prefab is saved
/// there, in both worlds and through a restart. The other's instances take what its file holds.
#[test]
fn a_prefab_saved_where_one_was_deleted_leaves_its_instances_alone() {
    let dir = Scratch::new("scene-files-prefab-saved-over");
    let (_, ids) = project(&dir.0, 2);
    let mut cx = started(&dir.0);
    cx.dev.hot_reload = Some(HotReload::start().expect("the thread"));
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("attached");
    stack.play(&mut cx, 0);
    let path = dir.0.join("holder.prefab");
    for (&id, x) in ids.iter().zip([3.0, 7.0]) {
        let at = Transform {
            translation: DVec3::new(x, 0.0, 0.0),
            ..Transform::IDENTITY
        };
        let child = Operation::Create {
            entity: None,
            parent: Some(id),
            components: vec![("Transform".into(), at.to_value())],
        };
        apply(&mut cx, &mut stack, "gg", vec![child]);
        if path.exists() {
            fs::remove_file(&path).expect("deleted");
            fs::remove_file(dir.0.join("holder.prefab.meta")).expect("deleted");
        }
        let saved = cx.save_prefab(id, Some(Path::new("holder.prefab")));
        let prefab = saved.expect("saved").prefab;
        let link = Operation::Link { entity: id, prefab };
        apply(&mut cx, &mut stack, "gg", vec![link]);
    }
    let children = |world: &World| {
        let of = |&id: &EntityId| {
            let children = world.children(world.entity(id).expect("alive"));
            let children = children.expect("alive");
            let at = children.map(|child| world.get::<Transform>(child).expect("placed"));
            at.map(|at| at.translation.x).collect::<Vec<_>>()
        };
        ids.iter().map(of).collect::<Vec<_>>()
    };
    let looks = |cx: &mut Context, stack: &mut Stack| {
        let since = SystemTime::now();
        let deadline = Instant::now() + Duration::from_secs(10);
        while cx.assets_looked().is_none_or(|at| at < since) {
            assert!(Instant::now() < deadline, "the watch looks");
            std::thread::sleep(Duration::from_millis(5));
            cx.take_reloaded(false);
            sync_watch(cx, stack);
        }
        assert_eq!(children(cx.world()), [[3.0], [7.0]]);
        assert_eq!(children(held(cx)), [[3.0], [7.0]]);
    };
    looks(&mut cx, &mut stack);
    let (mut cx, mut stack) = restarted(&dir, (cx, stack), false);
    looks(&mut cx, &mut stack);
    let text = fs::read_to_string(&path).expect("read");
    save(&path, &text.replace("7.0", "8.0"), 2);
    let deadline = Instant::now() + Duration::from_secs(10);
    while children(cx.world()) != [[3.0], [8.0]] {
        assert!(Instant::now() < deadline, "{:?}", children(cx.world()));
        std::thread::sleep(Duration::from_millis(5));
        cx.take_reloaded(false);
    }
}

/// A prefab that was renamed as another took its path keeps its instances across a restart, which
/// finds its file by its ID.
#[test]
fn a_restart_finds_a_renamed_prefab_whose_path_another_took() {
    let dir = Scratch::new("scene-files-prefab-back-elsewhere");
    let (_, ids) = project(&dir.0, 2);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("attached");
    stack.play(&mut cx, 0);
    let at = |name: &str| dir.0.join(name);
    for (&id, x) in ids.iter().zip([3.0, 7.0]) {
        let place = Transform {
            translation: DVec3::new(x, 0.0, 0.0),
            ..Transform::IDENTITY
        };
        let child = Operation::Create {
            entity: None,
            parent: Some(id),
            components: vec![("Transform".into(), place.to_value())],
        };
        apply(&mut cx, &mut stack, "gg", vec![child]);
        let saved = cx.save_prefab(id, Some(Path::new("tree.prefab")));
        let prefab = saved.expect("saved").prefab;
        let link = Operation::Link { entity: id, prefab };
        apply(&mut cx, &mut stack, "gg", vec![link]);
        if x == 3.0 {
            for (from, to) in [
                ("tree.prefab", "oak.prefab"),
                ("tree.prefab.meta", "oak.prefab.meta"),
            ] {
                fs::rename(at(from), at(to)).expect("renamed");
            }
        }
    }
    let links = |world: &World| {
        let of = |&id: &EntityId| {
            let entity = world.entity(id).expect("alive");
            let link = world.get::<crate::PrefabRoot>(entity).expect("linked");
            let children = world.children(entity).expect("alive");
            let x = |child| world.get::<Transform>(child).expect("placed").translation.x;
            (
                world.assets().prefab_path(link.0).to_owned(),
                children.map(x).collect::<Vec<_>>(),
            )
        };
        ids.iter().map(of).collect::<Vec<_>>()
    };
    let mut file = Snapshot::parse(snapshot_file(&cx), "kept".to_owned(), "Tested").expect("read");
    let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
    cx.scan_assets(false);
    file.follow(cx.catalog());
    let mut stack = Stack::default();
    stack.restore(&mut cx, &file, true).expect("restored");
    let expected = [
        ("oak.prefab".to_owned(), vec![3.0]),
        ("tree.prefab".to_owned(), vec![7.0]),
    ];
    assert_eq!(links(cx.world()), expected);
    assert_eq!(links(held(&cx)), expected);
    open_scene::save(&mut cx, None, false).expect("saved");
    assert_eq!(links(started(&dir.0).world()), expected);
}

/// A host's save writes the scenes edited in play too, each to its own file, for its watch to send
/// to both peers. Neither world applies it, and the edits still undo.
#[test]
fn a_hosts_save_writes_the_scenes_edited_in_play() {
    let dir = Scratch::new("scene-files-through-hosted-levels");
    let (mut cx, mut stack, main, [level]) = playing_levels(&dir, ["level"]);
    change(&mut cx, "scenes/level.ron");
    host(&mut stack);
    offered(&mut cx, &mut stack, set_x(level, 5.0), 0);
    let read = |name: &str| fs::read_to_string(dir.0.join("scenes").join(name)).expect("read");
    let before = read("main.ron");
    open_scene::save(&mut cx, None, true).expect("saved");
    assert_eq!(x(&load_transforms(&read("level.ron")), level), 5.0);
    assert_eq!(read("main.ron"), before, "no edits to save");
    assert_ne!(
        *cx.scene.scenes.files[0].text,
        read("level.ron"),
        "at a tick"
    );

    // Edited since the save, before the watch reads it.
    offered(&mut cx, &mut stack, set_x(level, 6.0), DELAY + 1);
    look_now(&mut cx, &mut stack);
    // As the copy's ticks might.
    let moved = Transform::from_translation(DVec3::X * 9.0);
    let copied = cx.world().entity(level).expect("alive");
    cx.world_mut().insert(copied, moved).expect("alive");
    offered(&mut cx, &mut stack, create(), 2 * (DELAY + 1));
    assert_eq!((x(cx.world(), level), x(keeping(&cx), level)), (9.0, 6.0));
    let applied = [&cx.scene.scenes.files[0], cx.dev.kept[0].file()];
    assert!(applied.iter().all(|file| *file.text == *read("level.ron")));
    assert_eq!(authors(&cx), ["gg"], "no edit of the file's");
    assert_eq!(kept_unsaved(&mut cx), ["scenes/level.ron"], "made since");

    // Both scenes, once both have edits.
    change(&mut cx, "scenes/main.ron");
    offered(&mut cx, &mut stack, set_x(main, 3.0), 3 * (DELAY + 1));
    open_scene::save(&mut cx, None, true).expect("saved");
    assert_eq!(x(&load_transforms(&read("main.ron")), main), 3.0);
    look_now(&mut cx, &mut stack);
    offered(&mut cx, &mut stack, set_x(main, 4.0), 4 * (DELAY + 1));
    assert!(kept_unsaved(&mut cx).is_empty());
}

/// A host's restart keeps its scenes as edited beside the copy that plays, in place or not, and its
/// saves write them. The copy goes on as its joiner's world does, with no author's log.
#[test]
fn a_hosts_restart_keeps_its_scenes_as_edited() {
    for in_place in [true, false] {
        let dir = Scratch::new("scene-files-through-hosted-restart");
        let (mut cx, mut stack, main, [level]) = playing_levels(&dir, ["level"]);
        apply(&mut cx, &mut stack, "gg", vec![set_x(main, 3.0)]);
        host(&mut stack);
        change(&mut cx, "scenes/level.ron");
        offered(&mut cx, &mut stack, set_x(level, 5.0), 0);
        // As the copy's ticks might.
        let moved = Transform::from_translation(DVec3::X * 9.0);
        let copied = cx.world().entity(level).expect("alive");
        cx.world_mut().insert(copied, moved).expect("alive");
        // As if the level had come in without its unsaved edits.
        assert_eq!(cx.held_edits_at(), 1);
        cx.world_mut().insert_resource(AsSaved(1));
        let hash = cx.world().hash();
        let logged = crate::testing::logged();
        let (mut cx, mut stack) = restarted(&dir, (cx, stack), in_place);
        assert!(!logged.codes.try_iter().any(|code| code == "snapshot.plays"));
        assert_eq!(cx.world().hash(), hash);
        assert_eq!(cx.held_edits_at(), 0, "it lacks them still");
        assert_eq!(in_place, authors(&cx).is_empty());
        let edited = cx.dev.edited.as_ref().expect("a copy plays");
        assert!(edited.open.edited, "still unsaved");
        assert_eq!((x(held(&cx), main), x(keeping(&cx), level)), (3.0, 5.0));
        assert_eq!(kept_unsaved(&mut cx), ["scenes/level.ron"]);
        // In place, the session goes on.
        let from = if in_place { DELAY + 1 } else { 0 };
        offered(&mut cx, &mut stack, set_x(level, 6.0), from);
        open_scene::save(&mut cx, None, true).expect("saved");
        let read = |name: &str| fs::read_to_string(dir.0.join("scenes").join(name)).expect("read");
        assert_eq!(x(&load_transforms(&read("main.ron")), main), 3.0);
        assert_eq!(x(&load_transforms(&read("level.ron")), level), 6.0);
    }
}

/// A host started again has its instances take what changed in their prefabs' files, with a copy
/// playing or without. Restarted in place, as its joiner is, both keep the prefabs as they were.
/// Either way, its save writes nothing of them as an instance's own.
#[test]
fn a_hosts_restart_writes_no_prefabs_values_as_an_instances() {
    let b2 = part(0x10, 0xb2);
    for (plays, in_place) in [(false, false), (true, false), (false, true), (true, true)] {
        let scene = lamp_scene("a.prefab", "");
        let (dir, path, mut cx, mut stack) = lamps("hosted-prefabs", &scene);
        if plays {
            stack.play(&mut cx, 0);
        }
        host(&mut stack);
        let parts = [(0xa1, None), (0xb2, Some(0xa1))];
        let larger = "Transform: (scale: (2.0, 2.0, 2.0))";
        let text = prefab(&parts).replace("Transform: ()", larger);
        save(&dir.0.join("a.prefab"), &text, 2);
        let hash = cx.world().hash();
        let (mut cx, _stack) = restarted(&dir, (cx, stack), in_place);
        assert_eq!(cx.world().hash() == hash, in_place);
        let mut worlds = vec![cx.world()];
        worlds.extend(cx.dev.edited.as_ref().map(|edited| &edited.world));
        assert_eq!(worlds.len(), 1 + usize::from(plays));
        for world in worlds {
            let there = |n| world.entity(part(0x10, n)).is_some();
            assert_eq!((there(0xb2), there(0xb3)), (true, in_place));
            let scale = world.get::<Transform>(world.entity(b2).expect("alive"));
            let scale = scale.expect("placed").scale;
            assert_eq!(scale, Vec3::splat(if in_place { 1.0 } else { 2.0 }));
        }
        open_scene::save(&mut cx, None, true).expect("saved");
        let saved = fs::read_to_string(&path).expect("read");
        assert_eq!(World::scene_ids(&saved).expect("reads").len(), 2, "{saved}");

        // Kept, a text that this build can't load gives way to the one there.
        let bad = prefab(&parts).replace("Transform", "Unknown");
        cx.keep_prefabs(&[("a.prefab".to_owned(), bad)]);
        let assets = cx.world().assets();
        let there = assets.prefab_text(assets.prefab("a.prefab").expect("loaded"));
        assert_eq!(**there.expect("loaded") == *text, !in_place);
    }
}

/// A run that restarts while a prefab's file is cut short, as in the middle of an edit, goes on with
/// what it held of the prefab. So its save keeps what the scene has under the prefab's entities.
///
/// The file's next good save reaches the instances, or warns that a session's keep what they were.
#[test]
fn a_restart_keeps_a_prefab_whose_file_does_not_load() {
    let b2 = part(0x10, 0xb2);
    for (hosts, in_place) in [(false, false), (true, false), (true, true)] {
        let scene = lamp_scene("a.prefab", "");
        let (dir, path, mut cx, mut stack) = lamps("cut-prefab", &scene);
        stack.play(&mut cx, 0);
        if hosts {
            host(&mut stack);
        }
        let file = dir.0.join("a.prefab");
        let was = fs::read_to_string(&file).expect("read");
        save(&file, was.strip_suffix("})\n").expect("whole"), 2);
        let hash = cx.world().hash();
        let logged = crate::testing::logged();
        let changed = || {
            let mut codes = logged.codes.try_iter();
            codes.any(|code| code == "asset.prefab_changed")
        };
        let (mut cx, _stack) = restarted(&dir, (cx, stack), in_place);
        assert_eq!(cx.world().hash(), hash);
        assert_eq!(changed(), in_place);
        cx.world().scene_loads(&scene).expect("its prefab is there");
        open_scene::save(&mut cx, None, hosts).expect("saved");
        let saved = fs::read_to_string(&path).expect("read");
        assert!(saved.contains(&format!("Parent: (\"{b2}\")")), "{saved}");

        let larger = "Transform: (scale: (2.0, 2.0, 2.0))";
        save(&file, &was.replace("Transform: ()", larger), 4);
        let taken = |cx: &Context| {
            let entity = cx.world().entity(b2).expect("alive");
            let transform = cx.world().get::<Transform>(entity).expect("placed");
            transform.scale == Vec3::splat(2.0)
        };
        let start = Instant::now();
        while !(if hosts { changed() } else { taken(&cx) }) {
            assert!(start.elapsed() < Duration::from_secs(30), "{hosts}");
            cx.take_reloaded(false);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(taken(&cx), !hosts);
    }
}

/// In a scene the copy changed to, an edit of a cell's entity isn't kept, and the refusal says why.
/// The scene's own entities' edits are, and a save writes them and no cell.
///
/// Neither a scene outside the project's scenes folders nor, in a game that isn't a project's, any
/// scene keeps an edit after a change.
#[test]
fn what_a_scene_changed_to_cant_keep_is_refused() {
    let dir = Scratch::new("scene-files-through-cells");
    let scenes = world_project(&dir.0);
    fs::copy(scenes.join("main.ron"), scenes.join("world.ron")).expect("copied");
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    stack.play(&mut cx, 0);
    change(&mut cx, "scenes/world.ron");
    bring_cells_in(&mut cx);
    let own = EntityId::new(OWN).expect("not zero");
    apply(&mut cx, &mut stack, "gg", vec![set_x(own, 90.0)]);
    assert!(stack.take_not_kept().is_none());
    apply(&mut cx, &mut stack, "gg", vec![set_x(id_of(1), 16.0)]);
    let refused = stack.take_not_kept().expect("a cell's").to_string();
    assert!(refused.contains("a cell's file holds"), "{refused}");
    let cell = fs::read(scenes.join("cells/1_0_0.ron")).expect("read");
    open_scene::save(&mut cx, None, false).expect("saved");
    let saved = fs::read_to_string(scenes.join("world.ron")).expect("read");
    assert!(saved.contains("90.0") && !saved.contains("16.0"), "{saved}");
    assert_eq!(
        fs::read(scenes.join("cells/1_0_0.ron")).expect("read"),
        cell
    );

    // No save writes a scene outside the project's scenes folders. Its edits hold up no other's.
    fs::create_dir(dir.0.join("levels")).expect("a directory");
    fs::copy(scenes.join("main.ron"), dir.0.join("levels/far.ron")).expect("copied");
    change(&mut cx, "levels/far.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(own, 80.0)]);
    let refused = stack.take_not_kept().expect("no save writes it");
    assert_eq!(refused.code(), "play.not_kept");
    assert!(kept_unsaved(&mut cx).is_empty());
    open_scene::save(&mut cx, None, false).expect("saved");

    let mut cx = Context::seeded(3).root(&dir.0);
    let mut stack = Stack::default();
    stack.play(&mut cx, 0);
    change(&mut cx, "scenes/world.ron");
    apply(&mut cx, &mut stack, "gg", vec![set_x(own, 90.0)]);
    let refused = stack.take_not_kept().expect("no scene to keep it");
    assert_eq!(refused.code(), "play.not_kept");
    assert_eq!(x(cx.world(), own), 90.0);
    assert!(cx.dev.kept.is_empty());
}

/// In a lockstep session, a file put back before its save applies is a save too.
///
/// The session's saves apply at a tick to come. The world ends as the file does.
#[test]
fn a_file_put_back_before_its_save_applies_applies_as_put_back() {
    let dir = Scratch::new("scene-files-lockstep");
    fs::create_dir_all(dir.0.join("scenes")).expect("a directory");
    let path = dir.0.join("scenes").join("level.ron");
    let mut file = crate::World::seeded(1);
    let a = file.spawn(Transform::IDENTITY);
    let old = file.save_scene(&[a]).expect("saved");
    save(&path, &old, 0);
    let mut cx = Context::seeded(2).root(&dir.0);
    let roots = cx.load_scene_file(&path).expect("loaded");
    let mut stack = Stack::default();
    let net = Net::Host(crate::args::Listen::at("127.0.0.1:0"));
    let code = crate::net::TESTED;
    stack.lockstep(Lockstep::start(&net, code, "Tested", crate::net::BUILD, &[]).expect("hosting"));
    look_now(&mut cx, &mut stack);
    let moved = Transform {
        translation: DVec3::new(1.0, 2.0, 3.0),
        ..Transform::IDENTITY
    };
    file.insert(a, moved).expect("alive");
    save(&path, &file.save_scene(&[a]).expect("saved"), 2);
    look_now(&mut cx, &mut stack);
    save(&path, &old, 4);
    look_now(&mut cx, &mut stack);
    for number in 0..=DELAY {
        assert!(stack.tick(&mut cx, Tick { number }));
    }
    assert_eq!(
        *cx.world().get::<Transform>(roots[0]).expect("one"),
        Transform::IDENTITY
    );
    assert_eq!(&*cx.scene.scenes.files[0].text, old);
}

/// A scene file saved in a lockstep session that ends before the save's tick applies as the run
/// leaves, to both worlds. The host's own save of its scene still sets back nothing of the copy's.
#[test]
fn a_file_saved_as_a_session_ends_applies_as_the_run_leaves() {
    // Offered alone, and gone into the inputs of a tick to come.
    for ticks in [0, 1] {
        let dir = Scratch::new("scene-files-session-ends");
        let (mut cx, mut stack, main) = playing(&dir);
        let net = Net::Host(crate::args::Listen::at("127.0.0.1:0"));
        let code = crate::net::TESTED;
        let hosts = |cx: &mut Context, stack: &mut Stack| {
            let net = Lockstep::start(&net, code, "Tested", crate::net::BUILD, &[]);
            stack.lockstep(net.expect("hosting"));
            look_now(cx, stack);
        };
        let leaves = |cx: &mut Context, stack: &mut Stack| {
            for number in 0..ticks {
                assert!(stack.tick(cx, Tick { number }), "{number}");
            }
            cx.session.asked = Some(crate::layer::Asked::Leave);
            stack.take_asked(cx);
        };
        let path = dir.0.join("scenes/main.ron");
        let mut file = load_transforms(&fs::read_to_string(&path).expect("read"));
        let entity = file.entity(main).expect("one");
        file.insert(entity, Transform::from_translation(DVec3::X))
            .expect("alive");
        hosts(&mut cx, &mut stack);
        save(&path, &file.save_scene(&[entity]).expect("saved"), 2);
        look_now(&mut cx, &mut stack);
        assert_eq!(x(cx.world(), main), 0.0, "at a tick to come");
        leaves(&mut cx, &mut stack);
        assert_eq!((x(cx.world(), main), x(held(&cx), main)), (1.0, 1.0));

        apply(&mut cx, &mut stack, "gg", vec![set_x(main, 2.0)]);
        hosts(&mut cx, &mut stack);
        open_scene::save(&mut cx, None, true).expect("saved");
        look_now(&mut cx, &mut stack);
        let copied = cx.world().entity(main).expect("alive");
        let moved = Transform::from_translation(DVec3::X * 5.0);
        cx.world_mut().insert(copied, moved).expect("alive");
        leaves(&mut cx, &mut stack);
        assert_eq!((x(cx.world(), main), x(held(&cx), main)), (5.0, 2.0));
        assert!(!open_scene::unsaved(&mut cx, 0));
        open_scene::save(&mut cx, None, false).expect("the file as last applied");
    }
}

/// A scene file saved while the run waits to join a session applies once the run leaves unjoined.
#[test]
fn a_file_saved_while_a_run_waits_to_join_applies_once_it_leaves() {
    let dir = Scratch::new("scene-files-unjoined");
    let (mut cx, mut stack, main) = playing(&dir);
    let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("bound");
    let address = silent.local_addr().expect("bound").to_string();
    let net = Net::Join(crate::args::Endpoint::Address(address));
    let code = crate::net::TESTED;
    stack.lockstep(Lockstep::start(&net, code, "Tested", crate::net::BUILD, &[]).expect("joining"));
    let mut file = load_transforms(&fs::read_to_string(dir.0.join("scenes/main.ron")).unwrap());
    let entity = file.entity(main).expect("one");
    file.insert(entity, Transform::from_translation(DVec3::X))
        .expect("alive");
    let text = file.save_scene(&[entity]).expect("saved");
    let read = ("scenes/main.ron".to_owned(), Ok(text.into()));
    cx.scene.scenes.dev.reloaded.push(read);
    sync_watch(&mut cx, &mut stack);
    cx.session.asked = Some(crate::layer::Asked::Leave);
    stack.take_asked(&mut cx);
    sync_watch(&mut cx, &mut stack);
    assert_eq!((x(cx.world(), main), x(held(&cx), main)), (1.0, 1.0));
}

/// The open scene owns its file's entities and those clients make into it.
///
/// It doesn't own the game's, nor another scene file's. An entity its file's save deleted stays
/// owned, and an undo restores it.
#[test]
fn the_open_scene_owns_its_files_entities_and_what_clients_make_into_it() {
    let dir = Scratch::new("open-scene-owns");
    let (mut file, ids) = project(&dir.0, 2);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let other = dir.0.join("scenes").join("other.ron");
    let mut theirs = World::seeded(3);
    let c = theirs.spawn(Transform::IDENTITY);
    save(&other, &theirs.save_scene(&[c]).expect("saved"), 0);
    cx.load_scene_file(&other).expect("loaded");
    cx.world_mut().spawn(Transform::IDENTITY);
    let made = apply(&mut cx, &mut stack, "agent", vec![create()]);
    let mut owns = sorted([&ids[..], &made[..]].concat());
    assert_eq!(owned_ids(&cx), owns);
    assert_eq!(cx.scene.scenes.open.made, made);
    look_now(&mut cx, &mut stack);
    theirs.spawn(Transform::IDENTITY);
    let all: Vec<Entity> = theirs.query::<Entity>().collect();
    save(&other, &theirs.save_scene(&all).expect("saved"), 2);
    look_now(&mut cx, &mut stack);
    assert_eq!(
        cx.world().query::<&Transform>().count(),
        6,
        "the other file's save applied"
    );
    assert_eq!(owned_ids(&cx), owns, "nor its create");
    let [a, b] = [ids[0], ids[1]].map(|id| file.entity(id).expect("alive"));
    file.despawn(b).expect("alive");
    save(
        &dir.0.join("scenes").join("main.ron"),
        &file.save_scene(&[a]).expect("saved"),
        4,
    );
    look_now(&mut cx, &mut stack);
    owns.retain(|&id| id != ids[1]);
    assert_eq!(owned_ids(&cx), owns, "b deleted by its file's save");
    let undo = Edit::Undo {
        author: "scenes/main.ron".to_owned(),
        force: false,
    };
    assert!(matches!(
        client(&mut cx, &mut stack, undo),
        Done::Stepped(Some(_))
    ));
    assert_eq!(owned_ids(&cx), sorted([&ids[..], &made[..]].concat()));
}

/// A file save that deletes an entity deletes its child and a game-made child.
///
/// An undo of the file's author restores all three. The scene owns the two its file held, not the
/// game's. A save writes the two as they were, without the game's.
#[test]
fn an_undo_of_its_files_save_brings_back_what_it_deleted_owned() {
    let dir = Scratch::new("open-scene-undo-save");
    let (mut file, ids) = project(&dir.0, 1);
    let b = file.entity(ids[0]).expect("alive");
    let [a, a1] = [0, 1].map(|_| file.spawn(Transform::IDENTITY));
    file.set_parent(a1, Some(a)).expect("no cycle");
    let main = dir.0.join("scenes").join("main.ron");
    save(&main, &file.save_scene(&[a, b]).expect("saved"), 0);
    let [a_id, a1_id] = [a, a1].map(|entity| file.id(entity).expect("alive"));
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    let world = cx.world_mut();
    let game = world.spawn(Transform::IDENTITY);
    let a_in = world.entity(a_id).expect("loaded");
    world.set_parent(game, Some(a_in)).expect("no cycle");
    let game = world.id(game).expect("alive");
    save(&main, &file.save_scene(&[b]).expect("saved"), 2);
    look_now(&mut cx, &mut stack);
    for id in [a_id, a1_id, game] {
        assert!(cx.world().entity(id).is_none(), "{id} deleted");
    }
    assert_eq!(owned_ids(&cx), [ids[0]]);
    let undo = Edit::Undo {
        author: "scenes/main.ron".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo);
    for id in [a_id, a1_id, game] {
        assert!(cx.world().entity(id).is_some(), "{id} back");
    }
    assert_eq!(owned_ids(&cx), sorted(vec![ids[0], a_id, a1_id]));
    open_scene::save(&mut cx, None, false).expect("saved");
    let loaded = load_transforms(&crate::ecs::read_scene(&main).expect("read"));
    let [a_at, a1_at] = [a_id, a1_id].map(|id| loaded.entity(id).expect("saved"));
    assert_eq!(loaded.parent(a1_at).expect("alive"), Some(a_at));
    assert!(loaded.entity(game).is_none(), "the game's");
}

/// An entity a client deleted comes back owned when the client undoes the delete.
///
/// This holds though its file's save took it out of the text in between. So a save doesn't leave
/// it out.
#[test]
fn what_its_files_save_takes_out_while_gone_comes_back_owned() {
    let dir = Scratch::new("open-scene-undo-gone");
    let (file, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    let delete = Operation::Delete { entity: ids[0] };
    apply(&mut cx, &mut stack, "agent", vec![delete]);
    let main = dir.0.join("scenes").join("main.ron");
    save(&main, &file.save_scene(&[]).expect("saved"), 2);
    look_now(&mut cx, &mut stack);
    let undo = Edit::Undo {
        author: "agent".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo);
    assert!(cx.world().entity(ids[0]).is_some(), "back");
    assert_eq!(owned_ids(&cx), [ids[0]]);
}

/// A save writes exactly the entities the open scene owns to its file, and changes no world.
///
/// It leaves out a game-made child. The watch's next look applies nothing of it, and nothing is
/// unsaved after. A gone owned entity stays owned, and an undo restores it.
#[test]
fn a_save_writes_what_the_open_scene_owns_which_the_watch_applies_nothing_of() {
    let logged = crate::testing::logged();
    let dir = Scratch::new("open-scene-save");
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let a = cx.world().entity(ids[0]).expect("loaded");
    let world = cx.world_mut();
    let game = world.spawn(Transform::IDENTITY);
    let kid = world.spawn(Transform::IDENTITY);
    world.set_parent(kid, Some(a)).expect("no cycle");
    let made = apply(
        &mut cx,
        &mut stack,
        "agent",
        vec![create(), set_x(ids[0], 5.0)],
    );
    assert!(open_scene::unsaved(&mut cx, 0));
    let hash = cx.world().hash();
    open_scene::save(&mut cx, None, false).expect("saved");
    assert_eq!(cx.world().hash(), hash, "no world changed");
    let path = dir.0.join("scenes").join("main.ron");
    let text = crate::ecs::read_scene(&path).expect("read");
    let d = cx.world().entity(made[0]).expect("alive");
    assert_eq!(text, cx.world().save_entities(&[a, d]).expect("saved"));
    assert_eq!(&*cx.scene.scenes.files[0].text, text);
    let loaded = load_transforms(&text);
    assert_eq!(
        (loaded.query::<Entity>().count(), x(&loaded, ids[0])),
        (2, 5.0)
    );
    for left in [game, kid] {
        let id = cx.world().id(left).expect("alive");
        assert!(loaded.entity(id).is_none(), "{id}, the game's");
    }
    assert!(!open_scene::unsaved(&mut cx, 0));
    look_now(&mut cx, &mut stack);
    assert_eq!(authors(&cx), ["agent"], "no edit of the file's");
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(codes.iter().any(|code| code == "scene.saved"), "{codes:?}");
    assert!(
        !codes.iter().any(|code| code == "scene.applied"),
        "{codes:?}"
    );
    // With d gone, its file's save leaves it out but still owns it, and an undo brings it back.
    apply(
        &mut cx,
        &mut stack,
        "agent",
        vec![Operation::Delete { entity: made[0] }],
    );
    open_scene::save(&mut cx, None, false).expect("saved");
    assert_eq!(cx.scene.scenes.open.made, made);
    assert!(!open_scene::unsaved(&mut cx, 0));
    let undo = Edit::Undo {
        author: "agent".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo);
    assert_eq!(owned_ids(&cx), sorted([ids[0], made[0]].to_vec()));
    assert!(open_scene::unsaved(&mut cx, 0));
}

/// A save is refused, saving nothing, in these cases:
///
/// - a file the watch hasn't applied;
/// - an untitled scene without a path;
/// - another scene file's path.
///
/// To a path, it saves there. That file is open from then on, and the old one is unwatched.
#[test]
fn a_save_is_refused_what_would_lose_an_edit_and_saves_as_another_file() {
    let dir = Scratch::new("open-scene-save-as");
    let (mut file, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let main = dir.0.join("scenes").join("main.ron");
    let other = dir.0.join("scenes").join("other.ron");
    save(&other, "(entities: {})\n", 0);
    cx.load_scene_file(&other).expect("loaded");
    look_now(&mut cx, &mut stack);
    let original = fs::read(&main).expect("read");
    fs::write(&main, [0xff]).expect("invalid UTF-8");
    look_now(&mut cx, &mut stack);
    let failed = cx.dev.reload.as_ref().expect("failed read");
    assert_eq!(failed.error.as_deref(), Some("scene.file"));
    let refused = open_scene::save(&mut cx, None, false).expect_err("an unreadable edit");
    assert_eq!(refused.code(), "scene.changed");
    assert_eq!(fs::read(&main).expect("read"), [0xff]);
    fs::write(&main, original).expect("restored");
    look_now(&mut cx, &mut stack);
    assert_eq!(cx.dev.reload.as_ref().expect("recovered").error, None);
    assert_eq!(cx.dev.counts.edits, 0, "the same text came back");
    // An agent's edit to the file, which the watch hasn't looked at.
    let a = file.entity(ids[0]).expect("alive");
    file.insert(
        a,
        Transform {
            translation: DVec3::X,
            ..Transform::IDENTITY
        },
    )
    .expect("alive");
    let edited = file.save_scene(&[a]).expect("saved");
    save(&main, &edited, 2);
    let refused = open_scene::save(&mut cx, None, false).expect_err("an edit unapplied");
    assert_eq!(refused.code(), "scene.changed", "{refused}");
    assert!(
        refused.to_string().contains(&main.display().to_string()),
        "{refused}"
    );
    assert_eq!(crate::ecs::read_scene(&main).expect("read"), edited, "kept");
    look_now(&mut cx, &mut stack);
    assert_eq!(x(cx.world(), ids[0]), 1.0);
    let to = |cx: &Context, path: &str, replace| open_scene::SaveTo {
        file: open_scene::resolve(cx, Path::new(path), false).expect("in the scenes folder"),
        replace,
    };
    let other = to(&cx, "scenes/other.ron", true);
    let watched = open_scene::save(&mut cx, Some(other), false).expect_err("another's");
    assert_eq!(watched.code(), "scene.watched", "{watched}");
    let revision = cx.dev.counts.edits;
    let new = to(&cx, "scenes/copy.ron", false);
    open_scene::save(&mut cx, Some(new), false).expect("saved as");
    assert_ne!(cx.dev.counts.edits, revision);
    assert!(cx.dev.reload.is_none(), "the old file is no longer open");
    let copy = dir.0.join("scenes").join("copy.ron");
    assert_eq!(crate::ecs::read_scene(&copy).expect("read"), edited);
    assert_eq!(open_scene::title(&cx), Some("scenes/copy.ron"));
    let watching: Vec<&str> = cx
        .scene
        .scenes
        .files
        .iter()
        .map(|file| file.author.as_str())
        .collect();
    assert_eq!(watching, ["scenes/copy.ron", "scenes/other.ron"]);
    assert!(!open_scene::unsaved(&mut cx, 0));
    // A file there that the game hasn't loaded is replaced only if asked.
    let level = dir.0.join("scenes").join("level.ron");
    save(&level, "(entities: {})\n", 0);
    let over = to(&cx, "scenes/level.ron", false);
    let exists = open_scene::save(&mut cx, Some(over), false).expect_err("another scene");
    assert_eq!(exists.code(), "scene.exists", "{exists}");
    assert_eq!(
        fs::read_to_string(&level).expect("read"),
        "(entities: {})\n"
    );
    assert_eq!(open_scene::title(&cx), Some("scenes/copy.ron"));
    let over = to(&cx, "scenes/level.ron", true);
    open_scene::save(&mut cx, Some(over), false).expect("replaced");
    assert_eq!(crate::ecs::read_scene(&level).expect("read"), edited);
    // An untitled scene saves only to a path.
    open_scene::new(&mut cx, &mut stack).expect("emptied");
    let untitled = open_scene::save(&mut cx, None, false).expect_err("untitled");
    assert_eq!(untitled.code(), "scene.untitled", "{untitled}");
}

/// A lockstep host's save is sent: it writes only the open scene's file, keeping the text last
/// applied.
///
/// So the watch's next look has the text kept as last applied, as both peers do at a tick, and
/// changes no world. Another path is refused, because no peer watches it.
#[test]
fn a_sent_save_writes_the_file_alone_for_the_watch_to_apply() {
    let dir = Scratch::new("open-scene-save-sent");
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    let applied = cx.scene.scenes.files[0].text.clone();
    // As the peers' ticks might.
    let ticks = |x| Edit::Apply {
        author: "ticks".to_owned(),
        operations: vec![set_x(ids[0], x)],
    };
    cx.apply_edit(ticks(9.0)).expect("set");
    open_scene::save(&mut cx, None, true).expect("saved");
    let main = dir.0.join("scenes").join("main.ron");
    let text = crate::ecs::read_scene(&main).expect("read");
    assert_ne!(text.as_str(), &*applied);
    assert_eq!(cx.scene.scenes.files[0].text, applied, "kept nothing");
    cx.apply_edit(ticks(10.0)).expect("set");
    look_now(&mut cx, &mut stack);
    assert_eq!(&*cx.scene.scenes.files[0].text, text, "kept by the watch");
    assert_eq!(x(cx.world(), ids[0]), 10.0);
    let file = open_scene::resolve(&cx, Path::new("scenes/copy.ron"), false).expect("a path");
    let replace = false;
    let to = open_scene::SaveTo { file, replace };
    let refused = open_scene::save(&mut cx, Some(to), true).expect_err("not watched");
    assert_eq!(refused.code(), "scene.watched", "{refused}");
}

/// While a copy plays, a save writes the world as edited, held aside.
///
/// A client's edits pass through to that world, and the copy's ticks don't. The copy's scene files
/// follow. Neither world applies the save, then or once `stop` brings the world as edited back.
#[test]
fn a_save_while_a_copy_plays_writes_the_world_as_edited() {
    let dir = Scratch::new("open-scene-save-playing");
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    apply(&mut cx, &mut stack, "agent", vec![set_x(ids[0], 3.0)]);
    stack.play(&mut cx, 0);
    apply(&mut cx, &mut stack, "agent", vec![set_x(ids[0], 7.0)]);
    // As the copy's ticks might.
    let ticks = Edit::Apply {
        author: "ticks".to_owned(),
        operations: vec![set_x(ids[0], 9.0)],
    };
    cx.apply_edit(ticks).expect("set");
    open_scene::save(&mut cx, None, false).expect("saved");
    let text = crate::ecs::read_scene(&dir.0.join("scenes").join("main.ron")).expect("read");
    let loaded = load_transforms(&text);
    assert_eq!(x(&loaded, ids[0]), 7.0, "the world as edited's");
    assert_eq!(
        &*cx.scene.scenes.files[0].text, text,
        "the copy's file follows"
    );
    look_now(&mut cx, &mut stack);
    assert_eq!(x(cx.world(), ids[0]), 9.0, "the copy, as it was");
    assert_eq!(stack.stop(&mut cx), Some(0));
    look_now(&mut cx, &mut stack);
    assert_eq!(x(cx.world(), ids[0]), 7.0);
    assert_eq!(authors(&cx), ["agent"], "no edit of the file's");
}

/// New is refused while the open scene has unsaved edits, unless discarded.
///
/// It deletes the scene's entities, keeping the game's own (a child of theirs becomes a root). It
/// leaves the scene untitled, its file unwatched and unchanged. Every author's history starts
/// afresh, and the layers are told. Untitled, the scene is unsaved once it owns an entity.
#[test]
fn new_empties_the_open_scene_and_starts_history_afresh() {
    let dir = Scratch::new("open-scene-new");
    let (_, ids) = project(&dir.0, 2);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let restored = std::rc::Rc::new(std::cell::Cell::new(0));
    stack.push_layer(Counted(restored.clone()));
    let a = cx.world().entity(ids[0]).expect("loaded");
    let world = cx.world_mut();
    let game = world.spawn(Transform::IDENTITY);
    let kid = world.spawn(Transform::IDENTITY);
    world.set_parent(kid, Some(a)).expect("no cycle");
    let made = apply(&mut cx, &mut stack, "agent", vec![create()]);
    let refused = open_scene::check_unsaved(&mut cx, 0, false).expect_err("unsaved");
    assert_eq!(refused.code(), "scene.unsaved", "{refused}");
    open_scene::check_unsaved(&mut cx, 0, true).expect("discarded");
    let main = dir.0.join("scenes").join("main.ron");
    let text = crate::ecs::read_scene(&main).expect("read");
    let serial = cx.world().serial();
    open_scene::new(&mut cx, &mut stack).expect("emptied");
    let world = cx.world();
    for id in [ids[0], ids[1], made[0]] {
        assert!(world.entity(id).is_none(), "{id}, the scene's");
    }
    assert!(world.contains(game) && world.contains(kid), "the game's");
    assert_eq!(world.parent(kid).expect("alive"), None);
    assert_ne!(world.serial(), serial);
    assert!(authors(&cx).is_empty());
    assert_eq!(restored.get(), 1);
    let undo = Edit::Undo {
        author: "agent".to_owned(),
        force: false,
    };
    assert_eq!(client(&mut cx, &mut stack, undo), Done::Stepped(None));
    assert_eq!(
        (open_scene::title(&cx), cx.scene.scenes.files.len()),
        (None, 0)
    );
    assert_eq!(
        crate::ecs::read_scene(&main).expect("read"),
        text,
        "on disk as it was"
    );
    assert!(!open_scene::unsaved(&mut cx, 0));
    apply(&mut cx, &mut stack, "agent", vec![create()]);
    assert!(open_scene::unsaved(&mut cx, 0));
}

/// Counts the calls of its `restored`.
struct Counted(std::rc::Rc<std::cell::Cell<u32>>);

impl crate::Layer for Counted {
    fn restored(&mut self, _: &mut Context) {
        self.0.set(self.0.get() + 1);
    }
}

/// Open is refused, changing nothing, in these cases:
///
/// - undiscarded unsaved edits;
/// - another scene file's path;
/// - a file that doesn't load;
/// - a file giving a game entity's ID.
///
/// Otherwise it replaces the open scene's entities with the file's, keeping the game's own. The
/// file is watched from then on, the old one not, and history starts afresh. Opening the open
/// scene's file again reverts it.
#[test]
fn open_puts_a_files_entities_in_place_of_the_open_scenes() {
    let dir = Scratch::new("open-scene-open");
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let scenes = dir.0.join("scenes");
    let mut level = World::seeded(4);
    let [p, q] = [0, 1].map(|_| level.spawn(Transform::IDENTITY));
    level.set_parent(q, Some(p)).expect("no cycle");
    save(
        &scenes.join("level2.ron"),
        &level.save_scene(&[p]).expect("saved"),
        0,
    );
    let [p, q] = [p, q].map(|entity| level.id(entity).expect("alive"));
    let other = scenes.join("other.ron");
    save(&other, "(entities: {})\n", 0);
    cx.load_scene_file(&other).expect("loaded");
    let game = cx.world_mut().spawn(Transform::IDENTITY);
    let game_id = cx.world().id(game).expect("alive");
    save(&scenes.join("broken.ron"), "(entities: {", 0);
    let taken = format!("(entities: {{\"{game_id}\": ()}})\n");
    save(&scenes.join("taken.ron"), &taken, 0);
    apply(&mut cx, &mut stack, "agent", vec![create()]);
    let resolve = |cx: &Context, path: &str| open_scene::resolve(cx, Path::new(path), true);
    let (hash, edits) = (cx.world().hash(), cx.scene.authors.logs(cx.world()).count());
    for (path, discard, code) in [
        ("scenes/level2.ron", false, "scene.unsaved"),
        ("scenes/other.ron", true, "scene.watched"),
        ("scenes/broken.ron", true, "scene.syntax"),
        ("scenes/taken.ron", true, "ecs.id_taken"),
    ] {
        let file = resolve(&cx, path).expect("in the scenes folder");
        let refused = open_scene::check_open(&mut cx, file, 0, discard).err();
        assert_eq!(
            refused.map(|error| error.code().as_str()),
            Some(code),
            "{path}"
        );
        assert_eq!(cx.world().hash(), hash, "{path}");
        assert_eq!(cx.scene.authors.logs(cx.world()).count(), edits, "{path}");
    }
    let file = resolve(&cx, "scenes/level2.ron").expect("in the scenes folder");
    let opening = open_scene::check_open(&mut cx, file, 0, true).expect("opens");
    open_scene::open(&mut cx, &mut stack, opening).expect("opened");
    let world = cx.world();
    assert!(world.entity(ids[0]).is_none() && world.contains(game));
    let q_in = world.entity(q).expect("made");
    assert_eq!(world.parent(q_in).expect("alive"), world.entity(p));
    assert_eq!(open_scene::title(&cx), Some("scenes/level2.ron"));
    let watching: Vec<&str> = cx
        .scene
        .scenes
        .files
        .iter()
        .map(|file| file.author.as_str())
        .collect();
    assert_eq!(watching, ["scenes/other.ron", "scenes/level2.ron"]);
    assert!(authors(&cx).is_empty());
    assert!(!open_scene::unsaved(&mut cx, 0));
    // Watched: its save applies, as its own edit.
    look_now(&mut cx, &mut stack);
    let moved = Transform {
        translation: DVec3::X,
        ..Transform::IDENTITY
    };
    level
        .insert(level.entity(p).expect("alive"), moved)
        .expect("alive");
    let roots = [level.entity(p).expect("alive")];
    save(
        &scenes.join("level2.ron"),
        &level.save_scene(&roots).expect("saved"),
        2,
    );
    look_now(&mut cx, &mut stack);
    assert_eq!(
        (x(cx.world(), p), authors(&cx)),
        (1.0, vec!["scenes/level2.ron".to_owned()])
    );
    // Opened again, it reverts.
    apply(&mut cx, &mut stack, "agent", vec![set_x(q, 9.0)]);
    let file = resolve(&cx, "scenes/level2.ron").expect("in the scenes folder");
    let opening = open_scene::check_open(&mut cx, file, 0, true).expect("opens");
    open_scene::open(&mut cx, &mut stack, opening).expect("opened");
    assert_eq!((x(cx.world(), p), x(cx.world(), q)), (1.0, 0.0));
}

/// A scene opens, and its file's saves apply, with entities under those a prefab's instance gives.
///
/// They come once the instance has: one under a part, another instance under that one, and one
/// under a part of the other instance. The save undoes whole.
#[test]
fn entities_under_a_prefabs_come_in_as_a_scene_opens_and_as_its_file_is_saved() {
    let dir = Scratch::new("scene-files-under-instance");
    project(&dir.0, 1);
    let scenes = dir.0.join("scenes");
    let id = |n: u64| EntityId::new(n).expect("not zero");
    let part = |root: u64| crate::ecs::linked(id(root), id(0xb2)).expect("an ID");
    save(
        &dir.0.join("lamp.prefab"),
        "(entities: {\n    \"00000000000000a1\": (Transform: ()),\n    \
         \"00000000000000b2\": (Parent: (\"00000000000000a1\"), Transform: ()),\n})\n",
        0,
    );
    let scene = |instances: &[u64]| {
        let mut text = "(entities: {\n    \"00000000000000c0\": (Transform: ()),\n".to_owned();
        for &n in instances {
            let (first, under, second, last) = (n, n + 1, n + 2, n + 3);
            let (first_part, second_part) = (part(first), part(second));
            text.push_str(&format!(
                "    \"{first:016x}\": (PrefabRoot: (\"lamp.prefab\"), Transform: ()),\n    \
                 \"{under:016x}\": (Parent: (\"{first_part}\"), Transform: ()),\n    \
                 \"{second:016x}\": (Parent: (\"{under:016x}\"), PrefabRoot: (\"lamp.prefab\"), \
                 Transform: ()),\n    \
                 \"{last:016x}\": (Parent: (\"{second_part}\"), Transform: ()),\n"
            ));
        }
        text.push_str("})\n");
        text
    };
    let path = scenes.join("lamps.ron");
    save(&path, &scene(&[0x10]), 0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let check = |cx: &Context, instances: &[u64]| {
        let mut read = cx.world().emptied();
        read.load_scene(&scene(instances)).expect("loads");
        assert_eq!(cx.world().hash().content, read.hash().content);
    };
    let file = open_scene::resolve(&cx, Path::new("scenes/lamps.ron"), true).expect("a scene");
    let opening = open_scene::check_open(&mut cx, file, 0, true).expect("opens");
    open_scene::open(&mut cx, &mut stack, opening).expect("opened");
    check(&cx, &[0x10]);
    look_now(&mut cx, &mut stack);
    save(&path, &scene(&[0x10, 0x20]), 2);
    look_now(&mut cx, &mut stack);
    let reload = cx.dev.reload.as_ref().expect("applied");
    assert_eq!(reload.error, None);
    check(&cx, &[0x10, 0x20]);
    let undo = Edit::Undo {
        author: "scenes/lamps.ron".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo);
    check(&cx, &[0x10]);
}

/// The ID an instance rooted at `root` gives its prefab's entity `n`.
pub(crate) fn part(root: u64, n: u64) -> EntityId {
    let id = |n| EntityId::new(n).expect("not zero");
    crate::ecs::linked(id(root), id(n)).expect("an ID")
}

/// A prefab's text of `entities`, each with its parent, both by the last digits of their IDs.
pub(crate) fn prefab(entities: &[(u64, Option<u64>)]) -> String {
    let entities = entities.iter().map(|(id, parent)| {
        let parent = parent.map_or_else(String::new, |up| format!("Parent: (\"{up:016x}\"), "));
        format!("    \"{id:016x}\": ({parent}Transform: ()),\n")
    });
    format!("(entities: {{\n{}}})\n", entities.collect::<String>())
}

/// A scene of `prefab`'s instance 0x10, with 0x11 under its part 0xb2, and `more` entities.
pub(crate) fn lamp_scene(prefab: &str, more: &str) -> String {
    format!(
        "(entities: {{\n\"0000000000000010\": (PrefabRoot: (\"{prefab}\"), Transform: ()),\n\
         \"0000000000000011\": (Parent: (\"{}\"), Transform: ()),\n{more}}})\n",
        part(0x10, 0xb2)
    )
}

/// A project with `scene` open, whose `a.prefab` and `b.prefab` both give 0xb2 under root 0xa1.
///
/// `a.prefab` also gives 0xb3 under 0xb2, and `b.prefab` 0xb4 under the root.
fn lamps(name: &str, scene: &str) -> (Scratch, PathBuf, Context, Stack) {
    let dir = Scratch::new(name);
    project(&dir.0, 1);
    let a = prefab(&[(0xa1, None), (0xb2, Some(0xa1)), (0xb3, Some(0xb2))]);
    let b = prefab(&[(0xa1, None), (0xb2, Some(0xa1)), (0xb4, Some(0xa1))]);
    save(&dir.0.join("a.prefab"), &a, 0);
    save(&dir.0.join("b.prefab"), &b, 0);
    let path = dir.0.join("scenes/main.ron");
    save(&path, scene, 0);
    let (mut cx, mut stack) = (started(&dir.0), Stack::default());
    look_now(&mut cx, &mut stack);
    (dir, path, cx, stack)
}

/// Checks that `cx`'s world holds what `scene` does.
#[track_caller]
fn check_holds(cx: &Context, scene: &str) {
    let mut read = cx.world().emptied();
    read.load_scene(scene).expect("loads");
    assert_eq!(cx.world().dump(), read.dump());
}

/// A prefab that only the world as edited has loaded, for the open scene's file saved as the copy
/// plays another scene, loads for the scene the copy plays too.
#[test]
fn a_prefab_loaded_for_the_world_as_edited_alone_loads_in_the_copy_next() {
    let dir = Scratch::new("scene-files-prefab-edited-first");
    let (mut cx, mut stack, _, _) = playing_levels(&dir, ["first"]);
    change(&mut cx, "scenes/first.ron");
    let lamp = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
    save(&dir.0.join("a.prefab"), &lamp, 0);
    let scene = lamp_scene("a.prefab", "");
    save(&dir.0.join("scenes/main.ron"), &scene, 2);
    look_now(&mut cx, &mut stack);
    let missing = cx.world().scene_assets(&scene).expect("reads");
    assert!(missing.is_empty(), "the copy would load it without end");
    save(&dir.0.join("scenes/first.ron"), &scene, 2);
    look_now(&mut cx, &mut stack);
    check_holds(&cx, &scene);
    stack.stop(&mut cx);
    check_holds(&cx, &scene);
}

/// A scene file saved with a new instance of what a generator and a grid's shapes make adds the
/// instance alone, in the copy and in the scene as edited. No edit holds what they made.
#[test]
fn a_saved_instance_of_a_generated_map_sets_none_of_its_tiles() {
    let made = "(entities: {\"00000000000000a1\": (Transform: (), TileMap: (), \
                TileGen: (width: 12, height: 8, surface: 3), Sand: (width: 4, height: 2, \
                materials: [(name: \"air\"), (name: \"wood\", motion: Static)], shapes: \
                [(material: \"wood\", form: Rect(x: 0, y: 1, width: 4, height: 1))]))})\n";
    let scene = lamp_scene("b.prefab", "");
    let (dir, path, mut cx, mut stack) = lamps("saved-generated-instance", &scene);
    save(&dir.0.join("ground.prefab"), made, 0);
    stack.play(&mut cx, 0);
    let ground_text = "\"0000000000000030\": (PrefabRoot: (\"ground.prefab\"), Transform: ()),\n";
    save(&path, &lamp_scene("b.prefab", ground_text), 2);
    look_now(&mut cx, &mut stack);
    let logged = |authors: &Authors, world: &World| {
        let logs = authors.logs(world).flat_map(|(_, log)| log.edits());
        let operations = logs.flat_map(|edit| edit.iter().map(ToString::to_string));
        operations.collect::<Vec<_>>()
    };
    let adds = [
        "create 0000000000000030",
        "add `Transform` to 0000000000000030",
    ];
    assert_eq!(logged(&cx.scene.authors, cx.world()), adds);
    let edited = cx.dev.edited.as_ref().expect("a copy plays");
    assert_eq!(logged(&edited.authors, &edited.world), adds);

    stack.stop(&mut cx);
    let world = cx.world_mut();
    crate::tile_gen::fill(world);
    let ground = EntityId::new(0x30).and_then(|id| world.entity(id));
    let ground = ground.expect("alive");
    let generator = world.get::<crate::TileGen>(ground).expect("one");
    let map = world.get::<crate::TileMap>(ground).expect("a map");
    assert_eq!(map.tiles, generator.generate());

    // Nor does the file put back as it was before a row that an undo has taken out since.
    let row = Operation::Set {
        entity: EntityId::new(0x30).expect("not zero"),
        component: "TileMap".into(),
        path: "tiles[1]".to_owned(),
        value: Value::String("oooooooooooo".into()),
    };
    apply(&mut cx, &mut stack, "gg", vec![row]);
    open_scene::save(&mut cx, None, false).expect("saved");
    look_now(&mut cx, &mut stack);
    client(&mut cx, &mut stack, step("gg", true));
    save(&path, &lamp_scene("b.prefab", ground_text), 4);
    look_now(&mut cx, &mut stack);
    assert_eq!(logged(&cx.scene.authors, cx.world()), adds);
}

/// What a prefab's generator and shapes made stays in its instances once its file drops those, or
/// an instance links another prefab. So it does in the scene as edited while a copy plays, which
/// hadn't made it, and in an instance deleted before the change and put back after.
#[test]
fn what_a_prefab_made_in_play_outlasts_its_generator() {
    let id = |n| EntityId::new(n).expect("not zero");
    let ground = |generator: &str, shape: &str| {
        format!(
            "(entities: {{\"00000000000000a1\": (Transform: (), TileMap: (), {generator} \
             Sand: (width: 4, height: 2, materials: [(name: \"air\"), \
             (name: \"wood\", motion: Static)], shapes: [{shape}]))}})\n"
        )
    };
    let sides = |seed: u32| {
        format!(
            "(entities: {{\"00000000000000a1\": (Transform: (), \
             TileGen: (seed: {seed}, width: 12, height: 8, surface: 3))}})\n"
        )
    };
    let generator = "TileGen: (width: 12, height: 8),";
    let floor = "(material: \"wood\", form: Rect(x: 0, y: 1, width: 4, height: 1))";
    let step_up = "(material: \"wood\", form: Rect(x: 0, y: 0, width: 2, height: 1))";
    let instances = [
        (0x20, "ground", ""),
        (0x30, "ground", ""),
        (0x40, "sides", "TileMap: ()"),
        (0x50, "sides", "TileMap: ()"),
    ];
    let instances = instances.map(|(n, prefab, map)| {
        format!("\"{n:016x}\": (PrefabRoot: (\"{prefab}.prefab\"), Transform: (), {map}),\n")
    });
    let (dir, path, _, _) = lamps("prefab-drops-generator", &lamp_scene("b.prefab", ""));
    save(&dir.0.join("ground.prefab"), &ground(generator, floor), 0);
    save(&dir.0.join("sides.prefab"), &sides(3), 0);
    save(&path, &lamp_scene("b.prefab", &instances.concat()), 0);
    let (mut cx, mut stack) = (started(&dir.0), Stack::default());
    look_now(&mut cx, &mut stack);
    stack.play(&mut cx, 0);
    let frame = |world: &mut World| {
        crate::tile_gen::fill(world);
        crate::sand::show(world);
    };
    let reload = |cx: &mut Context, name: &str, text: String| {
        let prefab = cx.world().assets().prefab(name).expect("loaded");
        cx.reload_prefab(prefab, &dir.0.join(name), text, false);
        frame(cx.world_mut());
    };
    // An instance's tiles and cells.
    let of = |world: &World, n| {
        let entity = world.entity(id(n)).expect("alive");
        let map = world.get::<crate::TileMap>(entity).expect("a map");
        let sand = world.get::<crate::Sand>(entity);
        let cells = sand.map(|sand| [0, 1].map(|y| sand.cells.material(0, y)));
        (map.tiles.clone(), cells)
    };
    let made = |cx: &Context| [0x20, 0x30, 0x40].map(|n| of(cx.world(), n));
    reload(&mut cx, "ground.prefab", ground(generator, step_up));
    let shown = made(&cx);
    assert!(shown.iter().all(|(tiles, _)| tiles.len() == 8));

    let delete = Operation::Delete { entity: id(0x30) };
    apply(&mut cx, &mut stack, "gg", vec![delete]);
    reload(&mut cx, "ground.prefab", ground("", ""));
    client(&mut cx, &mut stack, step("gg", true));
    let lamp = cx.world().entity(id(0x10)).expect("alive");
    let set = |n, component: &'static str, path: &str, value| Operation::Set {
        entity: id(n),
        component: component.into(),
        path: path.to_owned(),
        value,
    };
    let link = cx.world().get_field(lamp, "PrefabRoot", "");
    let link = set(0x40, "PrefabRoot", "", link.expect("linked"));
    apply(&mut cx, &mut stack, "gg", vec![link]);
    assert_eq!(made(&cx), shown);

    // What a save in play writes loads as shown. Its drawn map notes the seed that its prefab's
    // file gave since, so no load warns of it.
    let row = Value::String("oooooooooooo".into());
    let row = set(0x50, "TileMap", "tiles[1]", row);
    apply(&mut cx, &mut stack, "gg", vec![row]);
    reload(&mut cx, "sides.prefab", sides(4));
    let edited = held(&cx);
    let roots = [0x20, 0x50].map(|n| edited.entity(id(n)).expect("alive"));
    let text = edited.save_scene(&roots).expect("saved");
    let mut loaded = edited.emptied();
    let logged = crate::testing::logged();
    loaded.load_scene(&text).expect("loads");
    frame(&mut loaded);
    assert_eq!(logged.codes.try_iter().collect::<Vec<_>>(), [""; 0]);
    for n in [0x20, 0x50] {
        assert_eq!(of(&loaded, n), of(cx.world(), n));
    }

    stack.stop(&mut cx);
    frame(cx.world_mut());
    assert_eq!(made(&cx), shown);
}

/// Tiles and cells that a file leaves only in the scene, as it drops what made them, are unsaved
/// edits: the scene changed back to in play holds them. The file is a prefab's or the scene's.
#[test]
fn what_a_generator_gone_leaves_only_in_the_scene_is_an_unsaved_edit() {
    let id = |n: u64| EntityId::new(n).expect("not zero");
    let parts = |generator: &str, shape: &str| {
        format!(
            "Transform: (), TileMap: (), {generator} Sand: (width: 4, height: 2, materials: \
             [(name: \"air\"), (name: \"wood\", motion: Static)], shapes: [{shape}])"
        )
    };
    let generator = "TileGen: (width: 12, height: 8),";
    let floor = "(material: \"wood\", form: Rect(x: 0, y: 1, width: 4, height: 1))";
    let ground = |generator, shape| {
        let parts = parts(generator, shape);
        format!("(entities: {{\"00000000000000a1\": ({parts})}})\n")
    };
    let instance = "PrefabRoot: (\"ground.prefab\"), Transform: ()".to_owned();
    let scene = |more: &str| lamp_scene("b.prefab", &format!("\"{}\": ({more}),\n", id(0x20)));
    let held = |world: &World| {
        let entity = world.entity(id(0x20)).expect("alive");
        let map = world.get::<crate::TileMap>(entity).expect("a map");
        let sand = world.get::<crate::Sand>(entity).expect("a grid");
        (map.tiles.len(), sand.cells.material(0, 1))
    };
    for (prefabs, play, generator_goes) in [
        (true, false, true),
        (true, true, true),
        (true, true, false),
        (false, false, true),
        (false, true, true),
        (false, true, false),
    ] {
        let which = format!("prefab {prefabs}, play {play}, generator {generator_goes}");
        let (left, shape) = match generator_goes {
            true => ("", floor),
            false => (generator, ""),
        };
        let name = format!("generator-gone-{prefabs}-{play}-{generator_goes}");
        let (dir, path, _, _) = lamps(&name, &lamp_scene("b.prefab", ""));
        save(&dir.0.join("ground.prefab"), &ground(generator, floor), 0);
        let was = match prefabs {
            true => instance.clone(),
            false => parts(generator, floor),
        };
        save(&path, &scene(&was), 0);
        let (mut cx, mut stack) = (started(&dir.0), Stack::default());
        look_now(&mut cx, &mut stack);
        stack.attach(&mut cx).expect("attached");
        if play {
            stack.play(&mut cx, 0);
        }
        cx.draw_world(1.0, 0.0, 0);
        assert!(!open_scene::unsaved_edits(&mut cx, 0), "{which}");
        if prefabs {
            let prefab = cx.world().assets().prefab("ground.prefab").expect("loaded");
            let text = ground(left, shape);
            cx.reload_prefab(prefab, &dir.0.join("ground.prefab"), text, false);
        } else {
            save(&path, &scene(&parts(left, shape)), 2);
            look_now(&mut cx, &mut stack);
        }
        cx.draw_world(1.0, 0.0, 1);
        let shown = held(cx.world());
        assert_eq!(shown, (8, Some(1)), "{which}");
        assert!(open_scene::unsaved_edits(&mut cx, 1), "{which}");
        if play {
            cx.change_scene("scenes/main.ron").expect("changed");
            cx.confirm_scene();
            cx.draw_world(1.0, 0.0, 2);
            assert_eq!(held(cx.world()), shown, "{which}");
        }
        // Nor does the scene's file, saved for something else since, hold them.
        let more = format!("\"{}\": (Transform: ()),\n}})\n", id(0x30));
        let text = fs::read_to_string(&path)
            .expect("read")
            .replace("})\n", &more);
        save(&path, &text, 4);
        look_now(&mut cx, &mut stack);
        assert!(cx.world().entity(id(0x30)).is_some(), "{which}");
        assert!(open_scene::unsaved_edits(&mut cx, 3), "{which}");
        // Half of them save as a session's host, which takes its own save in at a tick.
        let hosts = prefabs;
        if hosts {
            host(&mut stack);
        }
        open_scene::save(&mut cx, None, hosts).expect("saved");
        if hosts {
            look_now(&mut cx, &mut stack);
            for number in 0..=DELAY {
                assert!(stack.tick(&mut cx, Tick { number }), "{number}");
            }
        }
        assert!(!open_scene::unsaved_edits(&mut cx, 4), "{which}");
        let edited = cx.dev.edited.as_ref().map(|edited| &edited.open);
        assert!(!edited.unwrap_or(&cx.scene.scenes.open).edited, "{which}");
    }
}

/// Files saved with an asset that the database doesn't know yet, as a pull brings them, apply once
/// a scan finds the asset: a prefab's file, and a scene's in the copy and the world as edited.
#[test]
fn a_file_naming_an_asset_by_id_before_a_scan_finds_it_applies_after() {
    let of_a = "\"0000000000000030\": (PrefabRoot: (\"a.prefab\"), Transform: ()),\n";
    let scene = lamp_scene("b.prefab", of_a);
    let (dir, path, mut cx, mut stack) = lamps("named-before-a-scan", &scene);
    stack.play(&mut cx, 0);
    let id = "00000000000000ff";
    let meta = gg_api::asset::Meta::new(id.parse().expect("an ID")).text();
    let lamp = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
    save(&dir.0.join("new.prefab"), &lamp, 0);
    fs::write(dir.0.join("new.prefab.meta"), meta).expect("written");

    let root = EntityId::new(0x30).and_then(|id| cx.world().entity(id));
    let link = cx.world().get::<crate::PrefabRoot>(root.expect("alive"));
    let a = link.expect("linked").0;
    let grown = format!(
        "(entities: {{\n\"00000000000000a1\": (Transform: ()),\n\"00000000000000b7\": (Parent: \
         (\"00000000000000a1\"), PrefabRoot: (\"{id}\"), Transform: ()),\n}})\n"
    );
    cx.reload_prefab(a, &dir.0.join("a.prefab"), grown, false);
    let grew = |world: &World| world.entity(part(0x30, 0xb7)).is_some();
    let scene = lamp_scene(id, of_a);
    save(&path, &scene, 2);
    look_now(&mut cx, &mut stack);
    let refused = cx.dev.reload.as_ref().expect("a refusal");
    assert_eq!(refused.error.as_deref(), Some("asset.no_prefab"));
    assert!(!grew(cx.world()));
    let waiting = cx.dev.refused_prefabs.as_ptr();
    cx.take_reloaded(false);
    let still = cx.dev.refused_prefabs.as_ptr();
    assert_eq!(waiting, still, "a frame with none due allocates nothing");

    cx.scan_assets(true);
    cx.take_reloaded(false);
    sync_watch(&mut cx, &mut stack);
    assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
    for world in [cx.world(), held(&cx)] {
        assert!(grew(world));
    }
    check_holds(&cx, &scene);
    stack.stop(&mut cx);
    check_holds(&cx, &scene);
}

/// A scene's and a prefab's files, refused as a prefab they link doesn't load, apply once its file
/// is fixed, in the copy and the world as edited.
///
/// The prefab's text reads and names what isn't there, or doesn't read. A look at a folder of
/// prefabs may load the file before anything else sees it fixed.
#[test]
fn files_refused_for_a_prefab_they_link_apply_once_its_file_is_fixed() {
    let lamp = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
    let of_a = "\"0000000000000030\": (PrefabRoot: (\"a.prefab\"), Transform: ()),\n";
    let (unknown, cut) = (lamp.replace("Transform", "Lantern"), lamp.replace("})", ""));
    for (name, broken, folder) in [
        ("prefab-unknown", &unknown, false),
        ("prefab-cut", &cut, false),
        ("prefab-cut-folder", &cut, true),
    ] {
        let (dir, path, mut cx, mut stack) = lamps(name, &lamp_scene("b.prefab", of_a));
        stack.play(&mut cx, 0);
        cx.take_reloaded(false);
        let file = dir.0.join("c/c.prefab");
        fs::create_dir(dir.0.join("c")).expect("a directory");
        if folder {
            cx.add_prefabs(dir.0.join("c")).expect("none yet");
        }
        save(&file, broken, 0);
        let a = cx.world().assets().prefab("a.prefab").expect("loaded");
        let grown = "(entities: {\n\"00000000000000a1\": (Transform: ()),\n\"00000000000000b7\": \
                     (Parent: (\"00000000000000a1\"), PrefabRoot: (\"c/c.prefab\"), Transform: \
                     ()),\n})\n";
        cx.reload_prefab(a, &dir.0.join("a.prefab"), grown.to_owned(), false);
        let scene = lamp_scene("c/c.prefab", of_a);
        save(&path, &scene, 2);
        look_now(&mut cx, &mut stack);
        let refused = cx.dev.reload.as_ref().expect("a refusal");
        assert!(refused.error.is_some(), "{name}");

        save(&file, &lamp, 2);
        // The watch reads a loaded prefab again.
        if let Some(c) = cx.world().assets().prefab("c/c.prefab") {
            cx.reload_prefab(c, &file, lamp.clone(), false);
        }
        cx.look_folders(false);
        cx.take_reloaded(false);
        sync_watch(&mut cx, &mut stack);
        assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
        for world in [cx.world(), held(&cx)] {
            assert!(world.entity(part(0x30, 0xb7)).is_some(), "{name}");
        }
        check_holds(&cx, &scene);
        stack.stop(&mut cx);
        check_holds(&cx, &scene);
    }
}

/// A refused scene's text is read again once or twice for the prefabs that come together, however
/// many come and whichever of the run's worlds hold its file. It applies with the one it lacked.
#[test]
fn a_refused_scene_isnt_read_for_each_prefab_that_comes() {
    let (dir, path, mut cx, mut stack) = lamps("prefabs-together", &lamp_scene("b.prefab", ""));
    stack.play(&mut cx, 0);
    let folder = dir.0.join("p");
    fs::create_dir(&folder).expect("a directory");
    cx.add_prefabs(&folder).expect("none yet");
    cx.take_reloaded(false);
    let scene = lamp_scene("p/9.prefab", "");
    save(&path, &scene, 2);
    look_now(&mut cx, &mut stack);
    assert!(cx.dev.reload.as_ref().expect("a refusal").error.is_some());

    let lamp = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
    let mut look = |names: std::ops::Range<u32>| {
        for name in names {
            save(&folder.join(format!("{name}.prefab")), &lamp, 0);
        }
        // A folder is looked at every 200 ms.
        std::thread::sleep(Duration::from_millis(210));
        READ.set(0);
        cx.look_folders(false);
        cx.take_reloaded(false);
        sync_watch(&mut cx, &mut stack);
        (READ.get(), cx.dev.reload.clone().expect("read").error)
    };
    for (names, refused) in [(0..9, true), (9..18, false)] {
        let (read, error) = look(names);
        assert!(read <= 2 && error.is_some() == refused, "{read}: {error:?}");
    }
    check_holds(&cx, &scene);
}

/// A scene's save stands as it's read with the fix of a prefab that the save before was refused
/// for.
///
/// The refused text applies where the file still holds it, though the watch read that again.
#[test]
fn a_scene_s_last_save_applies_as_the_prefab_it_links_is_fixed() {
    let lamp = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
    let refused = lamp_scene("c.prefab", "");
    let newer = lamp_scene("c.prefab", "\"0000000000000030\": (Transform: ()),\n");
    for (name, last) in [("prefab-newer", &newer), ("prefab-again", &refused)] {
        let (dir, path, mut cx, mut stack) = lamps(name, &lamp_scene("b.prefab", ""));
        let file = dir.0.join("c.prefab");
        save(&file, &lamp.replace("Transform", "Lantern"), 0);
        save(&path, &refused, 2);
        look_now(&mut cx, &mut stack);
        assert!(cx.dev.reload.as_ref().expect("a refusal").error.is_some());

        // One look reads both files, the scene's first.
        let read = ("scenes/main.ron".to_owned(), Ok(last.as_str().into()));
        cx.scene.scenes.dev.reloaded.push(read);
        let c = cx.world().assets().prefab("c.prefab").expect("loaded");
        cx.reload_prefab(c, &file, lamp.clone(), false);
        cx.take_reloaded(false);
        sync_watch(&mut cx, &mut stack);
        assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
        check_holds(&cx, last);
        assert_eq!(&*cx.scene.scenes.files[0].text, last);
    }
}

/// A scene's file saved with assets not loaded yet and a component to come applies once that is
/// registered.
///
/// While a model it names isn't there or doesn't load, no other change tries the text again. It
/// applies once the model's file does load.
#[test]
fn a_file_naming_a_component_to_come_and_assets_applies_once_all_load() {
    #[derive(Clone, Debug, Default, crate::Component)]
    struct Lantern;
    #[derive(Clone, Debug, Default, crate::Component)]
    struct Another;

    let model = crate::gltf::tests::model();
    let more = "\"0000000000000030\": (Lantern: (), ModelRoot: (\"gg:cube\"), Transform: ()),\n\
                \"0000000000000031\": (Sprite: (texture: Some(\"m.glb#0\"))),\n";
    let scene = lamp_scene("c.prefab", more);
    for (name, file) in [
        ("component-to-come", Some(&model[..])),
        ("component-model-cut", Some(&model[..model.len() / 2])),
        ("component-no-model", None),
    ] {
        let (dir, path, mut cx, mut stack) = lamps(name, &lamp_scene("b.prefab", ""));
        let frame = |cx: &mut Context, stack: &mut Stack| {
            cx.take_reloaded(false);
            sync_watch(cx, stack);
            cx.dev
                .reload
                .as_ref()
                .is_some_and(|reload| reload.error.is_some())
        };
        frame(&mut cx, &mut stack);
        let lamp = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
        save(&dir.0.join("c.prefab"), &lamp, 0);
        if let Some(bytes) = file {
            fs::write(dir.0.join("m.glb"), bytes).expect("written");
        }
        cx.scan_assets(true);
        save(&path, &scene, 2);
        look_now(&mut cx, &mut stack);
        assert!(frame(&mut cx, &mut stack), "{name}");

        cx.world_mut().register::<Lantern>().expect("registered");
        let refused = frame(&mut cx, &mut stack);
        assert_eq!(refused, file != Some(&model[..]), "{name}");
        let tried = cx.dev.counts.reloads;
        cx.world_mut().register::<Another>().expect("registered");
        frame(&mut cx, &mut stack);
        assert_eq!(cx.dev.counts.reloads, tried, "{name}");

        fs::write(dir.0.join("m.glb"), &model).expect("written");
        cx.scan_assets(true);
        let start = std::time::Instant::now();
        while frame(&mut cx, &mut stack) {
            assert!(start.elapsed() < Duration::from_secs(10), "{name}");
            std::thread::sleep(Duration::from_millis(10));
        }
        check_holds(&cx, &scene);
    }
}

/// A prefab without an instance keeps the text that loads as its file is saved with one that
/// doesn't, and takes that once the component it names is registered.
#[test]
fn a_prefab_without_instances_keeps_the_text_that_loads() {
    #[derive(Clone, Debug, Default, crate::Component)]
    struct Lantern;

    let (dir, _, mut cx, _) = lamps("prefab-alone", &lamp_scene("b.prefab", ""));
    let file = dir.0.join("a.prefab");
    let a = cx.add_prefab("a", &file).expect("loaded");
    let text = |cx: &Context| {
        cx.world()
            .assets()
            .prefab_text(a)
            .expect("read")
            .to_string()
    };
    let was = text(&cx);
    let lantern = was.replace("Transform: ()", "Transform: (), Lantern: ()");
    cx.reload_prefab(a, &file, lantern.clone(), false);
    cx.take_reloaded(false);
    assert_eq!(text(&cx), was);
    cx.world_mut().register::<Lantern>().expect("registered");
    cx.take_reloaded(false);
    assert_eq!(text(&cx), lantern);
}

/// A scene's file that linked a prefab by the path it had before a rename, saved with the link by
/// its new path or its ID, changes nothing else: the unsaved edits of the instance stay.
#[test]
fn a_file_whose_link_follows_its_prefab_keeps_the_instances_unsaved_edits() {
    let (dir, path, mut cx, mut stack) = lamps("link-follows", &lamp_scene("a.prefab", ""));
    stack.attach(&mut cx).expect("attached");
    write_id(&dir.0, "a.prefab", 0xf1);
    cx.scan_assets(true);
    stack.play(&mut cx, 0);
    let [root, part] = [EntityId::new(0x10).expect("an ID"), part(0x10, 0xb3)];
    apply(
        &mut cx,
        &mut stack,
        "gg",
        vec![set_x(root, 7.0), set_x(part, 6.0)],
    );
    let follows = |cx: &mut Context, stack: &mut Stack, link: &str, saves: u64| {
        save(&path, &lamp_scene(link, ""), saves);
        look_now(cx, stack);
        assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
        let edited = &cx.dev.edited.as_ref().expect("a copy plays").world;
        for world in [cx.world(), edited] {
            assert_eq!((x(world, root), x(world, part)), (7.0, 6.0), "{link}");
        }
    };
    rename(&dir.0, "a.prefab", "moved.prefab");
    cx.scan_assets(true);
    follows(&mut cx, &mut stack, "moved.prefab", 2);
    follows(&mut cx, &mut stack, "00000000000000f1", 4);
}

/// An asset of each kind for [`write_assets`], by the end of its file's name.
const KINDS: [&str; 4] = [".prefab", ".png", ".ttf", ".glb"];

/// Writes an asset file of each of [`KINDS`] in `dir`, named `name` and that.
fn write_assets(dir: &Path, name: &str) {
    let (color, depth) = (png::ColorType::Rgba, png::BitDepth::Eight);
    let files = [
        prefab(&[(0xa1, None), (0xb2, Some(0xa1))]).into_bytes(),
        crate::image::tests::png(color, depth, 1, &[9; 4], None),
        crate::font::INTER.file.to_vec(),
        crate::gltf::tests::model(),
    ];
    for (kind, bytes) in KINDS.iter().zip(files) {
        fs::write(dir.join(format!("{name}{kind}")), bytes).expect("written");
    }
}

/// Writes the ID files of [`write_assets`]' files, whose IDs are `first` and those after it.
fn write_ids(dir: &Path, name: &str, first: u64) {
    for (kind, id) in KINDS.iter().zip(first..) {
        write_id(dir, &format!("{name}{kind}"), id);
    }
}

/// Writes the ID file of the asset file `file` in `dir`, holding `id`.
fn write_id(dir: &Path, file: &str, id: u64) {
    let id = format!("{id:016x}").parse().expect("an ID");
    let text = gg_api::asset::Meta::new(id).text();
    fs::write(dir.join(format!("{file}.meta")), text).expect("written");
}

/// Renames the asset file `from` in `dir`, its ID file with it.
fn rename(dir: &Path, from: &str, to: &str) {
    for end in ["", ".meta"] {
        let [from, to] = [from, to].map(|name| dir.join(format!("{name}{end}")));
        fs::rename(from, to).expect("renamed");
    }
}

/// The ID that [`write_ids`] gives each file of [`write_assets`], where the first's is `first`.
fn id_in(first: u64) -> impl Fn(&str) -> String {
    move |file| {
        let kind = KINDS.iter().position(|kind| file.ends_with(kind));
        format!("{:016x}", first + kind.expect("of a kind") as u64)
    }
}

/// Entities from ID `first` on that name the assets of [`write_assets`], the model's image too,
/// each by what `named` gives for its file's name.
fn naming(first: u64, name: &str, named: impl Fn(&str) -> String) -> String {
    let [prefab, png, font, model] = KINDS.map(|kind| named(&format!("{name}{kind}")));
    let components = [
        format!("PrefabRoot: (\"{prefab}\"), Transform: ()"),
        format!("Sprite: (texture: Some(\"{png}\"))"),
        format!("Text: (font: Some(\"{font}\"))"),
        format!("ModelRoot: (\"{model}\"), Transform: ()"),
        format!("Sprite: (texture: Some(\"{model}#0\"))"),
    ];
    let entities = (first..).zip(components);
    let entities = entities.map(|(id, given)| format!("\"{id:016x}\": ({given}),\n"));
    entities.collect()
}

/// An asset that loaded before its ID file came goes by its ID from then on, in the scene's file, a
/// cell's and a prefab's, and in what a cell gone out keeps. So all of them read after a rename, in
/// the run and after a restart, though other files are at the old paths by then.
///
/// In a recorded run or a session it goes by its path to the end, because the other run was told
/// that.
#[test]
fn an_asset_goes_by_its_id_once_that_comes() {
    use crate::cells::{Cell, WorldCellsInternal};
    use crate::layer::Asked;
    use gg_core::math::IVec3;

    let dir = Scratch::new("late-ids");
    let scenes = world_project(&dir.0);
    let (mut cx, mut stack) = (started(&dir.0), Stack::default());
    bring_cells_in(&mut cx);
    write_assets(&dir.0, "late");
    let (path, cell) = (scenes.join("main.ron"), scenes.join("cells/1_0_0.ron"));
    let named = naming(0x20, "late", str::to_owned);
    let scene = fs::read_to_string(&path).expect("read");
    let scene = scene.replacen("entities: {\n", &format!("entities: {{\n{named}"), 1);
    save(&path, &scene, 2);
    look_now(&mut cx, &mut stack);
    assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
    let late = cx.world().assets().texture("late.png").expect("loaded");
    let sprite = crate::Sprite {
        texture: Some(late),
        ..crate::Sprite::default()
    };
    let add = Operation::Add {
        entity: id_of(1),
        component: "Sprite".into(),
        value: sprite.to_value(),
    };
    apply(&mut cx, &mut stack, "gg", vec![add]);
    stack.play(&mut cx, 0);
    let text = format!(
        "(entities: {{\n{}}})\n",
        naming(0x50, "late", str::to_owned)
    );
    let roots = cx.world_mut().load_scene(&text).expect("loads");
    let out = Cell(IVec3::new(4, 0, 0));
    let kept = cx.world_mut().keep_cell(out, &roots, false);
    assert_eq!(kept.expect("saved"), roots.len());

    let read = |path: &Path| crate::ecs::read_scene(path).expect("read");
    // How many kinds of asset `text` names by path, and by ID.
    let names = |text: &str| {
        let named = |of: &dyn Fn(&str) -> String| {
            let kinds = KINDS.iter().filter(|kind| {
                let name = of(&format!("late{kind}"));
                text.contains(&format!("\"{name}"))
            });
            kinds.count()
        };
        (named(&str::to_owned), named(&id_in(0xf0)))
    };
    write_ids(&dir.0, "late", 0xf0);
    let hash = cx.world().hash();
    cx.session.own.recorded = true;
    cx.scan_assets(true);
    assert_eq!(cx.world().hash(), hash, "as its replay goes");
    cx.session.own.recorded = false;
    let session = crate::net::Session::Peer(Box::new(hosting()));
    cx.session.asked = Some(Asked::Start(Box::new(session)));
    stack.take_asked(&mut cx);
    assert_eq!(cx.world().hash(), hash, "as its joiner goes");
    open_scene::save(&mut cx, None, true).expect("saved");
    assert_eq!(names(&read(&path)), (4, 0));
    cx.session.asked = Some(Asked::Leave);
    stack.take_asked(&mut cx);
    look_now(&mut cx, &mut stack);
    assert!(!unsaved(&mut cx, 0), "the file names them by path yet");

    let edited = |cx: &mut Context, stack: &mut Stack, to| {
        let entity = EntityId::new(0x20).expect("an ID");
        apply(
            cx,
            stack,
            "gg",
            vec![set_x(id_of(1), 10.0 + to), set_x(entity, to)],
        );
        open_scene::save(cx, None, false).expect("saved");
        assert_eq!(names(&read(&path)), (0, 4));
        assert_eq!(names(&read(&cell)), (0, 1));
        assert!(!unsaved(cx, 0));
    };
    edited(&mut cx, &mut stack, 6.0);
    for kind in KINDS {
        rename(&dir.0, &format!("late{kind}"), &format!("moved{kind}"));
    }
    cx.scan_assets(true);
    edited(&mut cx, &mut stack, 7.0);
    let holder = cx.world().entity(id_of(1)).expect("alive");
    let holder = cx.world().id(holder).expect("alive");
    let saved = cx.save_prefab(holder, Some(Path::new("holder.prefab")));
    let saved = read(&dir.0.join(saved.expect("saved").path));
    assert_eq!(names(&saved), (0, 1));
    write_assets(&dir.0, "late");
    write_ids(&dir.0, "late", 0x90);
    cx.scan_assets(true);
    let others = naming(0x80, "late", id_in(0x90));
    let others = cx.load_scene_assets(&format!("(entities: {{\n{others}}})\n"));
    assert!(others.expect("reads").is_empty());

    let logged = crate::testing::logged();
    let (mut cx, _stack) = restarted(&dir, (cx, stack), false);
    look_at(&mut cx, 45.0);
    cx.stream_stopped();
    cx.stream_stopped();
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let wrong = ["asset.stand_in", "cells.refused", "snapshot.hash"];
    assert!(
        !codes.iter().any(|code| wrong.contains(&code.as_str())),
        "{codes:?}"
    );
    let linked = |cx: &Context, id| {
        let entity = cx.world().entity(EntityId::new(id).expect("an ID"));
        let link = cx.world().get::<crate::PrefabRoot>(entity.expect("alive"));
        let link = link.expect("linked").0;
        cx.world().assets().prefab_path(link).to_owned()
    };
    assert_eq!([0x20, 0x50].map(|id| linked(&cx, id)), ["moved.prefab"; 2]);
    assert_eq!(linked(&started(&dir.0), 0x20), "moved.prefab");
}

/// A restart warns of a deleted file only where something still uses its asset: the playing copy,
/// the world as edited, an undo, a scene edited in play, what a cell gone out keeps, or a prefab
/// that only code spawns, which spawns still. Any other goes by no name from then on, so its path or
/// ID loads its file again once that's back. Another restart keeps it so.
#[test]
fn a_restart_warns_of_a_deleted_asset_only_where_something_uses_it() {
    use crate::assets::Asset;
    use crate::cells::{Cell, WorldCellsInternal};
    use gg_core::math::IVec3;

    let dir = Scratch::new("restart-deleted-assets");
    project(&dir.0, 1);
    let used = ["edited", "undone", "kept", "played", "cell", "spawned"];
    for (name, first) in used.iter().chain(&["unused"]).zip((0xa0..).step_by(16)) {
        write_assets(&dir.0, name);
        write_ids(&dir.0, name, first);
    }
    let own = |file: &str| file.to_owned();
    let scene = |entities: String| format!("(entities: {{\n{entities}}})\n");
    let main = scene(naming(0x10, "edited", own) + &naming(0x20, "undone", own));
    save(&dir.0.join("scenes/main.ron"), &main, 0);
    let level = scene(naming(0x30, "kept", own));
    save(&dir.0.join("scenes/level.ron"), &level, 0);
    save(&dir.0.join("scenes/last.ron"), &scene(String::new()), 0);
    let (mut cx, mut stack) = (started(&dir.0), Stack::default());
    look_now(&mut cx, &mut stack);
    stack.play(&mut cx, 0);
    let delete = |id| Operation::Delete {
        entity: EntityId::new(id).expect("an ID"),
    };
    apply(
        &mut cx,
        &mut stack,
        "gg",
        (0x20..0x25).map(delete).collect(),
    );
    change(&mut cx, "scenes/level.ron");
    let kept = EntityId::new(0x30).expect("an ID");
    apply(&mut cx, &mut stack, "gg", vec![set_x(kept, 3.0)]);
    change(&mut cx, "scenes/last.ron");
    let mut spawn = |name: &str, first| {
        let text = scene(naming(first, name, own));
        cx.load_scene_assets(&text).expect("reads");
        cx.world_mut().load_scene(&text).expect("loads")
    };
    spawn("played", 0x40);
    let cell = spawn("cell", 0x50);
    for entity in spawn("unused", 0x60) {
        cx.world_mut().despawn(entity).expect("alive");
    }
    let out = cx.world_mut().keep_cell(Cell(IVec3::ZERO), &cell, false);
    out.expect("saved");
    // Not the model's image, which no stand-in has.
    let parts = naming(0x70, "spawned", own);
    let parts = parts.lines().take(KINDS.len());
    let under = "\": (Parent: (\"00000000000000a1\"), ";
    let parts: String = parts.map(|part| part.replace("\": (", under)).collect();
    let shot = prefab(&[(0xa1, None)]).replace("})\n", &format!("{parts}}})\n"));
    let path = dir.0.join("shot.prefab");
    fs::write(&path, shot).expect("written");
    cx.add_prefab("shot.prefab", &path).expect("added");

    for name in used.iter().chain(&["unused"]) {
        for end in KINDS
            .iter()
            .flat_map(|kind| [kind.to_string(), format!("{kind}.meta")])
        {
            fs::remove_file(dir.0.join(format!("{name}{end}"))).expect("removed");
        }
    }
    let logged = crate::testing::logged();
    let run = restarted(&dir, (cx, stack), false);
    let codes = logged.codes.try_iter();
    let stood_in = codes.filter(|code| code == "asset.stand_in").count();
    assert_eq!(stood_in, used.len() * KINDS.len());
    write_assets(&dir.0, "unused");
    let (mut cx, stack) = restarted(&dir, run, false);
    let shot = cx.world().assets().prefab("shot.prefab").expect("loaded");
    let spawned = shot.spawn(&mut cx.world().clone(), Transform::IDENTITY);
    spawned.expect("its text finds the stand-ins");
    let named = KINDS.map(|kind| {
        let names = ["unused", "kept"].map(|name| format!("{name}{kind}"));
        names.map(|name| {
            let assets = cx.world().assets();
            assets.prefab(&name).is_some()
                || assets.texture(&name).is_some()
                || assets.font(&name).is_some()
                || assets.model(&name).is_some()
        })
    });
    assert_eq!(named, [[false, true]; 4]);
    let kept = cx.dev.kept[0].world.query::<&crate::PrefabRoot>().next();
    let kept = kept.expect("still linked").0;
    assert_eq!(cx.world().assets().prefab_path(kept), "kept.prefab");

    // The watch reads files in the order their assets were added, so it had read these by then.
    write_assets(&dir.0, "spawned");
    let start = Instant::now();
    while !cx.loaded_asset("spawned.png").0 {
        assert!(start.elapsed() < Duration::from_secs(30), "never read");
        std::thread::sleep(Duration::from_millis(5));
        cx.take_reloaded(false);
    }
    assert!(!cx.loaded_asset("unused.png").0);

    // Two load again before their ID files come back, and the others after.
    let first = [Asset::Prefab("unused.prefab"), Asset::Texture("unused.png")];
    cx.load_named(first, false);
    write_ids(&dir.0, "unused", 0x100);
    cx.scan_assets(true);
    let id = id_in(0x100);
    let text = scene(naming(0x80, "unused", &id));
    let missing = cx.load_scene_assets(&text).expect("reads");
    assert!(missing.is_empty(), "{missing:?}");
    let mut world = cx.world().clone();
    world.load_scene(&text).expect("loads");
    assert!(world.query::<&crate::ModelNode>().next().is_some());
    let (cx, _stack) = restarted(&dir, (cx, stack), false);
    let assets = cx.world().assets();
    let back = assets.prefab(&id(".prefab")).expect("loaded");
    assert!(assets.prefab_text(back).is_some());
    assert!(assets.texture(&id(".png")).is_some());
}

/// An asset that a restart forgot loads again once its files are back. Its names then find it, and
/// not the one forgotten, through each restart after: for the world, whose save keeps the edits of
/// a prefab's part, and for an undo that alone names it, once its files are gone again.
///
/// Once they're back, a save names each by its ID, and the model that stands in for one too.
#[test]
fn an_asset_back_after_a_restart_forgot_it_goes_on_as_any_other() {
    let dir = Scratch::new("forgotten-and-back");
    project(&dir.0, 0);
    let put = || {
        write_assets(&dir.0, "back");
        write_ids(&dir.0, "back", 0xf0);
    };
    let take = || {
        for file in KINDS
            .iter()
            .flat_map(|kind| [format!("back{kind}"), format!("back{kind}.meta")])
        {
            fs::remove_file(dir.0.join(file)).expect("removed");
        }
    };
    let path = dir.0.join("scenes/main.ron");
    let none = "(entities: {\n})\n";
    // Not the model's image, which no stand-in has.
    let named = naming(0x20, "back", id_in(0xf0));
    let named: Vec<&str> = named.lines().take(KINDS.len()).collect();
    let used = format!("(entities: {{\n{}\n}})\n", named.join("\n"));
    put();
    save(&path, none, 0);
    let (mut cx, mut stack) = (started(&dir.0), Stack::default());
    stack.attach(&mut cx).expect("attached");
    look_now(&mut cx, &mut stack);
    // Loaded, and used by nothing.
    assert!(cx.load_scene_assets(&used).expect("reads").is_empty());
    take();
    let logged = crate::testing::logged();
    let warned = || {
        let codes = logged.codes.try_iter();
        let codes = codes.filter(|code| ["asset.stand_in", "snapshot.hash"].contains(&&**code));
        codes.collect::<Vec<_>>()
    };
    let (mut cx, mut stack) = restarted(&dir, (cx, stack), false);
    assert!(warned().is_empty());

    put();
    cx.scan_assets(true);
    save(&path, &used, 2);
    look_now(&mut cx, &mut stack);
    let part = part(0x20, 0xb2);
    apply(&mut cx, &mut stack, "gg", vec![set_x(part, 5.0)]);
    let draws = |cx: &Context| cx.world().query::<&crate::MeshDraw>().count();
    let drawn = draws(&cx);
    let (mut cx, mut stack) = restarted(&dir, (cx, stack), false);
    assert!(warned().is_empty());
    assert!(drawn > 0 && draws(&cx) == drawn);
    open_scene::save(&mut cx, None, false).expect("saved");
    assert_eq!(x(started(&dir.0).world(), part), 5.0);
    let named = cx.world().assets().named_from((0, 0, 0, 0));
    let mut paths: Vec<&str> = named.map(|(_, path)| path).collect();
    paths.sort_unstable();
    assert!(paths.windows(2).all(|pair| pair[0] != pair[1]), "{paths:?}");

    let delete = |id| Operation::Delete {
        entity: EntityId::new(id).expect("an ID"),
    };
    let deletes = (0x20..0x24).map(delete).collect();
    apply(&mut cx, &mut stack, "gg", deletes);
    take();
    let (mut cx, mut stack) = restarted(&dir, (cx, stack), false);
    assert_eq!(warned(), ["asset.stand_in"; 4]);
    client(&mut cx, &mut stack, step("gg", true));
    put();
    cx.scan_assets(true);
    open_scene::save(&mut cx, None, false).expect("saved");
    let text = fs::read_to_string(&path).expect("read");
    assert!(!text.contains("\"back"), "{text}");
    let again = started(&dir.0);
    assert_eq!((x(again.world(), part), draws(&again)), (5.0, drawn));
    // A text that names the model loads it.
    let model = id_in(0xf0)(".glb");
    let model = format!("(entities: {{\"0000000000000030\": (ModelRoot: (\"{model}\"))}})");
    assert!(cx.load_scene_assets(&model).expect("reads").is_empty());
    let mut world = cx.world().emptied();
    world.load_scene(&model).expect("loads");
    assert!(world.query::<&ModelNode>().next().is_some());
}

/// Unlinking an instance puts its entities into the open scene, which a save then writes.
///
/// So does a redo of the unlink after a save, with an entity its prefab's file gave meanwhile.
#[test]
fn a_save_writes_the_entities_of_an_instance_unlinked() {
    let (dir, path, mut cx, mut stack) = lamps("unlinked-saved", &lamp_scene("a.prefab", ""));
    let entity = EntityId::new(0x10).expect("not zero");
    apply(
        &mut cx,
        &mut stack,
        "agent",
        vec![Operation::Unlink { entity }],
    );
    assert!(open_scene::unsaved(&mut cx, 0));
    let saved = |cx: &mut Context| {
        open_scene::save(cx, None, false).expect("saved");
        let text = fs::read_to_string(&path).expect("read");
        check_holds(cx, &text);
        text
    };
    let text = saved(&mut cx);
    assert!(text.contains(&part(0x10, 0xb3).to_string()), "{text}");

    client(&mut cx, &mut stack, step("agent", true));
    assert!(saved(&mut cx).contains("PrefabRoot"));
    let root = cx.world().entity(entity).expect("alive");
    let linked = cx.world().get::<crate::PrefabRoot>(root).expect("linked").0;
    let grown = prefab(&[
        (0xa1, None),
        (0xb2, Some(0xa1)),
        (0xb3, Some(0xb2)),
        (0xb5, Some(0xa1)),
    ]);
    cx.reload_prefab(linked, &dir.0.join("a.prefab"), grown, false);
    client(&mut cx, &mut stack, step("agent", false));
    let text = saved(&mut cx);
    for n in [0xb2, 0xb3, 0xb5] {
        assert!(text.contains(&part(0x10, n).to_string()), "{n:x}: {text}");
    }
}

/// A scene file saved with another prefab for an instance keeps what no prefab gave under it.
///
/// - An entity the file holds stays under the part both prefabs give, and so does one a client
///   made there since. So does an instance under it, given another prefab by the same save.
/// - One under a part only the old prefab gives moves up to the nearest that stays.
/// - The save undoes whole. A file that links an instance it had unlinked keeps them too.
#[test]
fn an_instance_given_another_prefab_keeps_the_scenes_own_entities() {
    let inner = |prefab: &str| {
        let up = part(0x10, 0xb2);
        let under = part(0x20, 0xb2);
        format!(
            "\"0000000000000020\": (Parent: (\"{up}\"), PrefabRoot: (\"{prefab}\"), Transform: \
             ()),\n\"0000000000000021\": (Parent: (\"{under}\"), Transform: ()),\n"
        )
    };
    let was = lamp_scene("a.prefab", &inner("a.prefab"));
    let (_dir, path, mut cx, mut stack) = lamps("another-prefab", &was);
    let made = |id: u64, up: EntityId| Operation::Create {
        entity: EntityId::new(id),
        parent: Some(up),
        components: Vec::new(),
    };
    let creates = vec![made(0x30, part(0x10, 0xb2)), made(0x31, part(0x10, 0xb3))];
    apply(&mut cx, &mut stack, "agent", creates);
    let before = cx.world().dump();
    let up = |cx: &Context, id: u64| {
        let world = cx.world();
        let entity = world
            .entity(EntityId::new(id).expect("not zero"))
            .expect("kept");
        world
            .parent(entity)
            .expect("alive")
            .and_then(|up| world.id(up))
    };
    let applied = |cx: &mut Context, stack: &mut Stack, text: &str, saves: u64| {
        save(&path, text, saves);
        look_now(cx, stack);
        assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
    };

    applied(
        &mut cx,
        &mut stack,
        &lamp_scene("b.prefab", &inner("b.prefab")),
        2,
    );
    let parts = [part(0x10, 0xb2), part(0x20, 0xb2)];
    assert_eq!([up(&cx, 0x11), up(&cx, 0x20)], [Some(parts[0]); 2]);
    assert_eq!(
        [up(&cx, 0x21), up(&cx, 0x30)],
        [Some(parts[1]), Some(parts[0])]
    );
    assert_eq!(
        up(&cx, 0x31),
        EntityId::new(0x10),
        "out of the part that went"
    );
    client(&mut cx, &mut stack, step("scenes/main.ron", true));
    assert_eq!(cx.world().dump(), before);

    let unlinked = was.replacen("PrefabRoot: (\"a.prefab\"), ", "", 1);
    let own = format!(
        "\"{0}\": (Parent: (\"0000000000000010\"), Transform: ()),\n}})\n",
        parts[0]
    );
    applied(&mut cx, &mut stack, &unlinked.replace("})\n", &own), 4);
    applied(&mut cx, &mut stack, &was, 6);
    assert_eq!([up(&cx, 0x11), up(&cx, 0x20)], [Some(parts[0]); 2]);
    assert_eq!(
        [up(&cx, 0x21), up(&cx, 0x30)],
        [Some(parts[1]), Some(parts[0])]
    );
}

/// A saved scene file that holds itself what a prefab gave applies as it reads and undoes whole, or
/// is refused whole.
#[test]
fn a_file_that_takes_entities_of_an_instance_as_its_own_applies() {
    let root = "0000000000000010";
    let [b2, b3, b4] = [0xb2, 0xb3, 0xb4].map(|n| part(0x10, n));
    let own = |id: EntityId, more: &str| format!("\"{id}\": ({more}Transform: ()),\n");
    let under = |up: &str| format!("Parent: (\"{up}\"), ");
    let link = |prefab: &str| format!("PrefabRoot: (\"{prefab}\"), ");
    let scene = |entities: String| format!("(entities: {{\n{entities}}})\n");
    let id = |n: u64| EntityId::new(n).expect("not zero");
    let first = own(id(5), "");
    // Its root sorts after its parts, by depth.
    let deep_of = |prefab: &str| under("0000000000000005") + &link(prefab);
    let deep = deep_of("b.prefab");
    let kid = own(id(0x12), &under(&b3.to_string()));
    let inner = crate::ecs::linked(b2, id(0xb3)).expect("an ID");
    let follows = format!("CameraFollow: (target: Some(\"{b2}\")), ");
    let follows = own(id(0x13), &follows);
    let cases = [
        // Another prefab, with an entity of the old one's kept, and what's under it.
        (
            lamp_scene("a.prefab", &kid),
            lamp_scene("b.prefab", &(own(b3, &under(root)) + &kid)),
        ),
        // The instance dropped, but for one of its entities.
        (lamp_scene("a.prefab", ""), scene(own(b2, ""))),
        // Unlinked, with a link of its own for one of its entities.
        (
            scene(first.clone() + &own(id(0x10), &deep)),
            scene(
                first
                    + &own(id(0x10), &under("0000000000000005"))
                    + &own(b2, &link("a.prefab"))
                    + &own(b4, ""),
            ),
        ),
        // An instance under one that a link now gives itself goes, whatever its prefab gave.
        (
            scene(own(id(0x10), "") + &own(b2, &(under(root) + &link("a.prefab")))),
            scene(own(id(0x10), &link("b.prefab"))),
        ),
        // The same, but for what the file holds itself of that prefab's.
        (
            scene(own(id(0x10), "") + &own(b2, &(under(root) + &link("a.prefab")))),
            scene(own(id(0x10), &link("b.prefab")) + &own(inner, &under(&b2.to_string()))),
        ),
        // Linked, and made with it, where the scene held an entity it gives.
        (
            scene(own(b2, "") + &own(b3, &under(&b2.to_string())) + &kid),
            lamp_scene("a.prefab", &kid),
        ),
        // The same, under what the scene held under that entity.
        (
            scene(own(b2, "") + &own(id(0x5), &under(&b2.to_string()))),
            scene(own(id(0x5), "") + &own(id(0x10), &deep_of("a.prefab"))),
        ),
        // Linked, where the scene held its root under such an entity.
        (
            scene(
                own(b2, "")
                    + &own(id(0x5), &under(&b2.to_string()))
                    + &own(id(0x10), &under("0000000000000005")),
            ),
            scene(own(id(0x5), "") + &own(id(0x10), &deep_of("a.prefab"))),
        ),
        // Linked, with a camera that follows an entity the prefab now gives.
        (
            scene(own(id(0x10), "") + &own(b2, &under(root)) + &follows),
            scene(own(id(0x10), &link("b.prefab")) + &follows),
        ),
    ];
    for (at, (old, new)) in cases.into_iter().enumerate() {
        let named = own(id(0x40), &link("a.prefab")) + &own(id(0x41), &link("b.prefab"));
        let [old, new] = [old, new].map(|text| text.replace("})\n", &(named.clone() + "})\n")));
        let (_dir, path, mut cx, mut stack) = lamps(&format!("taken-as-its-own-{at}"), &old);
        let before = cx.world().dump();
        save(&path, &new, 2);
        look_now(&mut cx, &mut stack);
        let reload = cx.dev.reload.as_ref().expect("applied");
        assert_eq!(reload.error, None, "case {at}");
        check_holds(&cx, &new);
        client(&mut cx, &mut stack, step("scenes/main.ron", true));
        assert_eq!(cx.world().dump(), before, "case {at}");
    }

    // One that both texts have under such an entity, with the root under it in the world, is
    // refused whole: moved out, nothing would put it back.
    let kept = own(id(0x5), &under(&b2.to_string()));
    let up = under("0000000000000005");
    let old = scene(own(b2, "") + &kept + &own(id(0x10), &up) + &own(id(0x40), &link("a.prefab")));
    let new = lamp_scene("a.prefab", &(kept + &own(id(0x40), &link("a.prefab"))));
    let (_dir, path, mut cx, mut stack) = lamps("taken-in-a-ring", &old);
    let before = cx.world().dump();
    save(&path, &new, 2);
    look_now(&mut cx, &mut stack);
    let reload = cx.dev.reload.as_ref().expect("read");
    assert_eq!(reload.error.as_deref(), Some("ecs.parent_cycle"));
    assert_eq!(cx.world().dump(), before);
}

/// A saved scene file keeps the entities it holds itself where an unsaved link gives them.
#[test]
fn a_file_keeps_its_entities_from_an_authors_link() {
    let entity = EntityId::new(0x10).expect("not zero");
    let b3 = part(0x10, 0xb3);
    let of_b = "\"0000000000000012\": (PrefabRoot: (\"b.prefab\"), Transform: ()),\n";
    let applies = |cx: &mut Context, stack: &mut Stack, path: &Path, new: &str| {
        let before = cx.world().dump();
        save(path, new, 4);
        look_now(cx, stack);
        assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
        check_holds(cx, new);
        client(cx, stack, step("scenes/main.ron", true));
        assert_eq!(cx.world().dump(), before);
    };

    // The file links the instance to another prefab, and an undo had linked it again.
    let (_dir, path, mut cx, mut stack) = lamps("own-past-an-undo", &lamp_scene("a.prefab", of_b));
    let unlink = vec![Operation::Unlink { entity }];
    apply(&mut cx, &mut stack, "agent", unlink);
    open_scene::save(&mut cx, None, false).expect("saved");
    client(&mut cx, &mut stack, step("agent", true));
    let own = format!("\"{b3}\": (Parent: (\"{entity}\"), Transform: ()),\n{of_b}");
    applies(&mut cx, &mut stack, &path, &lamp_scene("b.prefab", &own));

    // The file drops an entity that an author put an instance under, and holds a part of that.
    let scene = lamp_scene("a.prefab", of_b);
    let (_dir, path, mut cx, mut stack) = lamps("own-of-one-that-goes", &scene);
    let a = cx.world().assets().prefab("a.prefab").expect("loaded");
    let make = Operation::Create {
        entity: EntityId::new(0x15),
        parent: Some(entity),
        components: vec![("PrefabRoot".into(), crate::PrefabRoot(a).to_value())],
    };
    apply(&mut cx, &mut stack, "agent", vec![make]);
    let own = format!("\"{}\": (Transform: ()),\n{of_b}", part(0x15, 0xb3));
    applies(
        &mut cx,
        &mut stack,
        &path,
        &format!("(entities: {{\n{own}}})\n"),
    );
}

/// A save writes what an unlink leaves in the world, whoever unlinked the instance.
///
/// - An edit that also takes an entity out of the instance and deletes the rest.
/// - A saved file, of an instance that an author gave another prefab.
/// - An undo of a file's save that linked it, after a save of the scene linked.
/// - An undo or redo of a change of its link, forced past another author's.
#[test]
fn a_save_writes_what_any_unlink_leaves() {
    let entity = EntityId::new(0x10).expect("not zero");
    let [b2, b3, b4] = [0xb2, 0xb3, 0xb4].map(|n| part(0x10, n));
    let of_b = "\"0000000000000012\": (PrefabRoot: (\"b.prefab\"), Transform: ()),\n";
    let started = |name: &str| lamps(name, &lamp_scene("a.prefab", of_b));
    let saved = |cx: &mut Context, path: &Path, holds: &[EntityId]| {
        open_scene::save(cx, None, false).expect("saved");
        let text = fs::read_to_string(path).expect("read");
        check_holds(cx, &text);
        for id in holds {
            assert!(text.contains(&format!("\"{id}\": (")), "{id}: {text}");
        }
        text
    };

    let (_dir, path, mut cx, mut stack) = started("unlink-unpacked");
    let unpack = vec![
        Operation::Unlink { entity },
        Operation::Reparent {
            entity: b2,
            parent: None,
        },
        Operation::Delete { entity },
    ];
    apply(&mut cx, &mut stack, "agent", unpack);
    saved(&mut cx, &path, &[b2, b3]);

    let (_dir, path, mut cx, mut stack) = started("unlink-of-another");
    let b = cx.world().assets().prefab("b.prefab").expect("loaded");
    let set = Operation::Set {
        entity,
        component: "PrefabRoot".into(),
        path: String::new(),
        value: crate::PrefabRoot(b).to_value(),
    };
    apply(&mut cx, &mut stack, "agent", vec![set]);
    let link = "PrefabRoot: (\"a.prefab\"), ";
    let own = format!("\"{b2}\": (Parent: (\"{entity}\"), Transform: ()),\n{of_b}");
    let unlinked = lamp_scene("a.prefab", &own).replacen(link, "", 1);
    save(&path, &unlinked, 2);
    look_now(&mut cx, &mut stack);
    assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
    saved(&mut cx, &path, &[b2, b4]);

    let (_dir, path, mut cx, mut stack) = started("unlink-undone");
    apply(
        &mut cx,
        &mut stack,
        "agent",
        vec![Operation::Unlink { entity }],
    );
    let text = saved(&mut cx, &path, &[b2, b3]);
    let mut relinked = lamp_scene("a.prefab", of_b);
    relinked.push('\n');
    assert_ne!(text, relinked);
    save(&path, &relinked, 4);
    look_now(&mut cx, &mut stack);
    assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
    let text = saved(&mut cx, &path, &[]);
    assert!(!text.contains(&format!("\"{b3}\": (")), "{text}");
    client(&mut cx, &mut stack, step("scenes/main.ron", true));
    saved(&mut cx, &path, &[b2, b3]);

    let (_dir, path, mut cx, mut stack) = started("unlink-forced");
    let remove = Operation::Remove {
        entity,
        component: "PrefabRoot".into(),
    };
    apply(&mut cx, &mut stack, "bob", vec![remove]);
    client(&mut cx, &mut stack, step("bob", true));
    let b = cx.world().assets().prefab("b.prefab").expect("loaded");
    let set = Operation::Set {
        entity,
        component: "PrefabRoot".into(),
        path: String::new(),
        value: crate::PrefabRoot(b).to_value(),
    };
    apply(&mut cx, &mut stack, "agent", vec![set]);
    let (author, force) = ("bob".to_owned(), true);
    client(&mut cx, &mut stack, Edit::Redo { author, force });
    saved(&mut cx, &path, &[b4]);

    // What that undo takes out takes along what its own link gives.
    let (_dir, path, mut cx, mut stack) = started("unlink-forced-under");
    let prefab = |cx: &Context, name: &str| {
        let prefab = cx.world().assets().prefab(name).expect("loaded");
        crate::PrefabRoot(prefab).to_value()
    };
    let set = Operation::Set {
        entity,
        component: "PrefabRoot".into(),
        path: String::new(),
        value: prefab(&cx, "b.prefab"),
    };
    apply(&mut cx, &mut stack, "bob", vec![set]);
    let link = Operation::Add {
        entity: b4,
        component: "PrefabRoot".into(),
        value: prefab(&cx, "a.prefab"),
    };
    let unlink = vec![Operation::Unlink { entity }, link];
    apply(&mut cx, &mut stack, "agent", unlink);
    let (author, force) = ("bob".to_owned(), true);
    client(&mut cx, &mut stack, Edit::Undo { author, force });
    assert!(cx.world().entity(part(b4.get(), 0xb2)).is_none());
    saved(&mut cx, &path, &[]);
}

/// A prefab's file that gives an entity whose ID one of the scene's own has, linked otherwise, is
/// refused until that one goes. A save would write a scene that doesn't load.
#[test]
fn a_prefabs_file_takes_over_no_linked_entity() {
    let b4 = part(0x10, 0xb4);
    let own = format!(
        "\"{b4}\": (Parent: (\"0000000000000010\"), PrefabRoot: (\"b.prefab\"), Transform: ()),\n"
    );
    let scene = lamp_scene("a.prefab", &own);
    let (dir, path, mut cx, mut stack) = lamps("prefab-takes-linked", &scene);
    let a = cx.world().assets().prefab("a.prefab").expect("loaded");
    let gives = prefab(&[(0xa1, None), (0xb2, Some(0xa1)), (0xb4, Some(0xa1))]);
    let file = dir.0.join("a.prefab");
    let before = cx.world().dump();
    cx.reload_prefab(a, &file, gives.clone(), false);
    assert_eq!(cx.world().dump(), before);
    open_scene::save(&mut cx, None, false).expect("saved");
    check_holds(&cx, &fs::read_to_string(&path).expect("read"));

    apply(
        &mut cx,
        &mut stack,
        "agent",
        vec![Operation::Delete { entity: b4 }],
    );
    cx.reload_prefab(a, &file, gives, false);
    let given = cx.world().entity(b4).expect("given");
    assert!(cx.world().get::<crate::PrefabRoot>(given).is_none());
}

/// An instance takes in an entity that its prefab's file gives again, where the scene holds what it
/// set on that one. So a save holds what the world does.
///
/// The scene was opened while the file lacked the entity. The file gives it again as the game runs,
/// or before a restart.
#[test]
fn an_instance_takes_in_an_entity_its_prefabs_file_gives_again() {
    for restarts in [false, true] {
        let b3 = part(0x10, 0xb3);
        let set = format!("\"{b3}\": (Transform: (translation: (3.0, 0.0, 0.0))),\n");
        let scene = lamp_scene("a.prefab", &set);
        let (dir, path, mut cx, mut stack) = lamps("taken-in", &scene);
        let a = cx.world().assets().prefab("a.prefab").expect("loaded");
        let file = dir.0.join("a.prefab");
        let whole = fs::read_to_string(&file).expect("read");
        let without = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
        cx.reload_prefab(a, &file, without, false);
        let opened = (path.clone(), "scenes/main.ron".to_owned());
        let opening = open_scene::check_open(&mut cx, opened, 0, true).expect("opens");
        open_scene::open(&mut cx, &mut stack, opening).expect("opened");
        let own = cx.world().entity(b3).expect("the scene's own");
        assert_eq!(cx.world().parent(own).expect("alive"), None);

        let logged = crate::testing::logged();
        if restarts {
            (cx, stack) = restarted(&dir, (cx, stack), false);
        } else {
            cx.reload_prefab(a, &file, whole, false);
        }
        let mut codes = logged.codes.try_iter();
        assert!(codes.any(|code| code == "ecs.prefab_took"));
        let world = cx.world();
        let taken = world.entity(b3).expect("taken in");
        let up = world.parent(taken).expect("alive");
        assert_eq!(up, world.entity(part(0x10, 0xb2)));
        assert_eq!(x(world, b3), 3.0);
        open_scene::save(&mut cx, None, false).expect("saved");
        check_holds(&cx, &fs::read_to_string(&path).expect("read"));
        drop(stack);
    }
}

/// A save whose text wouldn't load again is refused, and the file keeps what it has.
#[test]
fn a_save_that_would_not_load_is_refused() {
    let of_b = "\"0000000000000012\": (PrefabRoot: (\"b.prefab\"), Transform: ()),\n";
    let scene = lamp_scene("a.prefab", of_b);
    let (_dir, path, mut cx, mut stack) = lamps("save-that-wont-load", &scene);
    // Code moves an entity out of the instance that gives it, and an author links it.
    let b3 = part(0x10, 0xb3);
    let of = |n| cx.world().entity(EntityId::new(n).expect("not zero"));
    let (given, other) = (of(b3.get()).expect("given"), of(0x12));
    let world = cx.world_mut();
    world.set_parent(given, other).expect("alive");
    let b = world.assets().prefab("b.prefab").expect("loaded");
    let link = Operation::Add {
        entity: b3,
        component: "PrefabRoot".into(),
        value: crate::PrefabRoot(b).to_value(),
    };
    apply(&mut cx, &mut stack, "agent", vec![link]);
    let error = open_scene::save(&mut cx, None, false).expect_err("it wouldn't load");
    assert!(format!("{error:#}").contains("isn't saved"), "{error:#}");
    assert_eq!(fs::read_to_string(&path).expect("read"), scene);
}

/// A prefab's file saved without some of its entities keeps what it didn't give under them.
///
/// It moves to the nearest ancestor that stays, warning `ecs.prefab_left`, and a save writes it
/// there.
#[test]
fn what_is_under_an_entity_its_prefab_no_longer_gives_moves_up() {
    let logged = crate::testing::logged();
    let more = format!(
        "\"0000000000000012\": (Parent: (\"{}\"), Transform: ()),\n",
        part(0x10, 0xb3)
    );
    let (dir, path, mut cx, mut stack) = lamps("part-gone", &lamp_scene("a.prefab", &more));
    let id = |n: u64| EntityId::new(n).expect("not zero");
    let root = cx.world().entity(id(0x10)).expect("alive");
    let linked = cx.world().get::<crate::PrefabRoot>(root).expect("linked").0;
    stack.play(&mut cx, 0);
    assert!(!open_scene::unsaved(&mut cx, 0));
    let _ = logged.codes.try_iter().count();
    cx.reload_prefab(
        linked,
        &dir.0.join("a.prefab"),
        prefab(&[(0xa1, None)]),
        false,
    );
    let codes: Vec<String> = logged.codes.try_iter().collect();
    let left = codes.iter().filter(|code| *code == "ecs.prefab_left");
    assert_eq!(left.count(), 2 * 2, "in the copy and as edited: {codes:?}");
    assert!(open_scene::unsaved(&mut cx, 0));
    stack.stop(&mut cx);
    let world = cx.world();
    for n in [0x11, 0x12] {
        let entity = world.entity(id(n)).expect("kept");
        assert_eq!(world.parent(entity).expect("alive"), Some(root), "{n:x}");
    }
    open_scene::save(&mut cx, None, false).expect("saved");
    check_holds(&cx, &fs::read_to_string(&path).expect("read"));
}

/// A scene file saved after a prefab's file dropped a part that its last text named applies whole,
/// though that text no longer loads.
///
/// - What was under the part or named it is as the file has it now, even where it has nothing, and
///   even if an author had taken the component away.
/// - Unsaved edits of other entities stay.
#[test]
fn a_file_applies_whole_after_a_prefab_drops_a_part_it_named() {
    let id = |n: u64| EntityId::new(n).expect("not zero");
    let dropped = part(0x10, 0xb3);
    let entity = |n: u64, more: &str| format!("\"{n:016x}\": ({more}Transform: ()),\n");
    let under = |up: EntityId| format!("Parent: (\"{up}\"), ");
    let follows = |at: &str| format!("CameraFollow: (target: {at}), ");
    let kept = entity(0x20, "") + &entity(0x21, &under(id(0x20)));
    let kept = kept + &entity(0x22, &follows("Some(\"0000000000000020\")"));
    let named = follows(&format!("Some(\"{dropped}\")"));
    let was = entity(0x12, &under(dropped))
        + &entity(0x13, &under(id(0x20)))
        + &entity(0x14, &named)
        + &entity(0x15, &named)
        + &entity(0x16, &named);
    let now = entity(0x12, "") + &entity(0x13, "") + &entity(0x14, "");
    let now = lamp_scene(
        "a.prefab",
        &(kept.clone() + &now + &[0x15, 0x16].map(|n| entity(n, &follows("None"))).concat()),
    );
    let was = lamp_scene("a.prefab", &(kept + &was));
    let (dir, path, mut cx, mut stack) = lamps("part-gone-then-saved", &was);
    stack.play(&mut cx, 0);
    let taken = Operation::Remove {
        entity: id(0x16),
        component: "CameraFollow".into(),
    };
    apply(&mut cx, &mut stack, "gg", vec![taken]);
    let unsaved = vec![
        Operation::Reparent {
            entity: id(0x21),
            parent: Some(id(0x11)),
        },
        Operation::Set {
            entity: id(0x22),
            component: "CameraFollow".into(),
            path: "target".into(),
            value: Value::Option(None),
        },
    ];
    apply(&mut cx, &mut stack, "gg", unsaved);
    let root = cx.world().entity(id(0x10)).expect("alive");
    let linked = cx.world().get::<crate::PrefabRoot>(root).expect("linked").0;
    let without = prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
    cx.reload_prefab(linked, &dir.0.join("a.prefab"), without, false);
    save(&path, &now, 2);
    look_now(&mut cx, &mut stack);
    assert_eq!(cx.dev.reload.as_ref().expect("applied").error, None);
    for world in [cx.world(), held(&cx)] {
        let up = |n: u64| {
            let entity = world.entity(id(n)).expect("alive");
            let up = world.parent(entity).expect("alive");
            up.and_then(|up| world.id(up))
        };
        assert_eq!([0x12, 0x13, 0x21].map(up), [None, None, Some(id(0x11))]);
        let follows = |n: u64| {
            let entity = world.entity(id(n)).expect("alive");
            let follow = world.get::<crate::CameraFollow>(entity);
            follow.map(|follow| follow.target)
        };
        assert_eq!(
            [0x14, 0x15, 0x16, 0x22].map(follows),
            [None, Some(None), Some(None), Some(None)]
        );
    }
    client(&mut cx, &mut stack, step("gg", true));
    check_holds(&cx, &now);
    stack.stop(&mut cx);
    check_holds(&cx, &now);
}

/// A save is refused, not left hanging, where its parents and the world's make a ring.
///
/// The file puts one entity under another, which the game has put under the first, and drops a
/// third.
#[test]
fn a_save_whose_parents_make_a_ring_with_the_worlds_is_refused() {
    let dir = Scratch::new("parents-ring");
    project(&dir.0, 1);
    let path = dir.0.join("scenes/main.ron");
    save(&path, &prefab(&[(1, None), (2, None), (3, Some(1))]), 0);
    let (mut cx, mut stack) = (started(&dir.0), Stack::default());
    look_now(&mut cx, &mut stack);
    let world = cx.world_mut();
    let [a, b] = [1, 2].map(|n| world.entity(EntityId::new(n).expect("not zero")));
    world.set_parent(b.expect("alive"), a).expect("code may");
    let before = world.dump();
    save(&path, &prefab(&[(1, Some(2)), (2, None)]), 2);
    look_now(&mut cx, &mut stack);
    let error = cx.dev.reload.as_ref().expect("looked").error.clone();
    assert_eq!(error.as_deref(), Some("ecs.parent_cycle"));
    assert_eq!(cx.world().dump(), before);
}

/// Open and new delete a model root with its nodes, which scenes don't save, and anything code put
/// under them.
///
/// They do it like a change of its model does. Its file, opened again, respawns the nodes under
/// the same IDs. A file may give an entity a node's ID, which the node frees as it goes.
#[test]
fn open_and_new_take_a_models_nodes_with_its_root() {
    let dir = Scratch::new("open-scene-model");
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let (model, _) = crate::model::tests::added(&mut cx, "m", crate::model::tests::imported());
    // First in ID order, so that its delete comes before those of what the scene owns.
    let root_id = EntityId::new(1).expect("not zero");
    let create = Operation::Create {
        entity: Some(root_id),
        parent: None,
        components: vec![("ModelRoot".into(), ModelRoot(model).to_value())],
    };
    apply(&mut cx, &mut stack, "agent", vec![create]);
    open_scene::save(&mut cx, None, false).expect("saved");
    let nodes = |world: &World| {
        let nodes = world.query::<(Entity, &ModelNode)>();
        let ids = nodes.map(|(node, _)| world.id(node).expect("alive"));
        sorted(ids.collect())
    };
    let spawned = nodes(cx.world());
    assert_eq!(spawned.len(), 4);
    let world = cx.world_mut();
    let node = world.entity(spawned[0]).expect("alive");
    let a = world.entity(ids[0]).expect("loaded");
    world.set_parent(a, Some(node)).expect("code may");
    let held = world.spawn(Transform::IDENTITY);
    world.set_parent(held, Some(node)).expect("code may");

    let open = |cx: &mut Context, stack: &mut Stack, path: &str| {
        let file = open_scene::resolve(cx, Path::new(path), true);
        let file = file.expect("in the scenes folder");
        let opening = open_scene::check_open(cx, file, 0, true).expect("opens");
        open_scene::open(cx, stack, opening).expect("opened");
    };
    open(&mut cx, &mut stack, "scenes/main.ron");
    let world = cx.world();
    assert_eq!(nodes(world), spawned, "spawned again, under the same IDs");
    let a = world.entity(ids[0]).expect("the file's");
    assert_eq!(world.parent(a).expect("alive"), None, "as its file has it");
    assert!(!world.contains(held), "gone with the node it was under");
    assert!(!open_scene::unsaved(&mut cx, 0));

    let node = format!("(entities: {{\"{}\": ()}})\n", spawned[0]);
    save(&dir.0.join("scenes").join("node.ron"), &node, 0);
    open(&mut cx, &mut stack, "scenes/node.ron");
    let world = cx.world();
    let entity = world.entity(spawned[0]).expect("the file's");
    assert!(world.get::<ModelNode>(entity).is_none());
    assert_eq!((world.entity(root_id), nodes(world)), (None, vec![]));
    open(&mut cx, &mut stack, "scenes/main.ron");

    open_scene::new(&mut cx, &mut stack).expect("emptied");
    let world = cx.world();
    assert_eq!((world.entity(root_id), world.entity(ids[0])), (None, None));
    assert_eq!(nodes(world), []);
}

/// A path names a scene file from the asset root, relative or absolute, in its folder's own form.
///
/// These are refused:
///
/// - a path outside the scenes folders;
/// - a file to open that isn't there;
/// - a directory to save in that isn't;
/// - any path in a game that isn't a project's.
#[test]
fn a_path_names_a_scene_file_in_the_projects_scenes_folders() {
    let dir = Scratch::new("open-scene-paths");
    project(&dir.0, 1);
    let cx = started(&dir.0);
    let main = dir.0.join("scenes").join("main.ron");
    let resolve = |path: &Path, existing| open_scene::resolve(&cx, path, existing);
    let found = (main.clone(), "scenes/main.ron".to_owned());
    assert_eq!(
        resolve(Path::new("scenes/main.ron"), true).expect("found"),
        found
    );
    assert_eq!(resolve(&main, true).expect("found"), found);
    let dotted = dir
        .0
        .join("scenes")
        .join("..")
        .join("scenes")
        .join("new.ron");
    let new = (
        dir.0.join("scenes").join("new.ron"),
        "scenes/new.ron".to_owned(),
    );
    assert_eq!(resolve(&dotted, false).expect("to save as"), new);
    fs::write(dir.0.join("outside.ron"), "(entities: {})\n").expect("written");
    for (path, existing, code) in [
        ("outside.ron", true, "scene.bad_path"),
        ("scenes/../outside.ron", false, "scene.bad_path"),
        ("scenes/none.ron", true, "scene.file"),
        ("scenes/none/new.ron", false, "scene.file"),
    ] {
        let refused = resolve(Path::new(path), existing).err();
        assert_eq!(
            refused.map(|error| error.code().as_str()),
            Some(code),
            "{path}"
        );
    }
    let none = open_scene::resolve(&Context::seeded(3), &main, true).err();
    assert_eq!(
        none.map(|error| error.code().as_str()),
        Some("engine.no_project")
    );
}

/// The open scene keeps a gone entity's ID while a log keeps it for an undo, and lets it go with
/// the log. A snapshot leaves it out, because a restored run has no log to bring it back.
#[test]
fn the_open_scene_lets_go_of_gone_entities_as_the_log_does() {
    let dir = Scratch::new("open-scene-gone");
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let made = apply(&mut cx, &mut stack, "agent", vec![create(), create()]);
    let [kept, deleted] = made[..] else {
        panic!("two made: {made:?}");
    };
    let delete = Operation::Delete { entity: deleted };
    apply(&mut cx, &mut stack, "agent", vec![delete]);
    assert_eq!(
        cx.scene.scenes.open.made,
        sorted(made.clone()),
        "for the delete's undo"
    );
    let of = snapshot::Of {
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
    let text = snapshot::write(&of, &Run::Playing, "Tested", &[], 3).expect("written");
    let snapshot = Snapshot::parse(text, "kept".to_owned(), "Tested").expect("read");
    let open = snapshot.open.as_ref().expect("an open scene");
    assert_eq!(
        open.made,
        [kept],
        "no log of a restored run undoes the delete"
    );
    // A create undone keeps its ID for the redo, until the author's step after the edit that
    // replaces the redo.
    let undo = Edit::Undo {
        author: "agent".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo.clone());
    client(&mut cx, &mut stack, undo);
    assert_eq!(
        cx.scene.scenes.open.made,
        sorted(made.clone()),
        "for the redo"
    );
    assert!(made.iter().all(|&id| cx.world().entity(id).is_none()));
    apply(&mut cx, &mut stack, "agent", vec![set_x(ids[0], 1.0)]);
    apply(&mut cx, &mut stack, "agent", vec![set_x(ids[0], 2.0)]);
    assert!(cx.scene.scenes.open.made.is_empty(), "let go with the redo");
}

/// A playing copy has a copy of the open scene, and what clients make into it passes through to
/// the world as edited's.
///
/// A snapshot keeps the open scene of the run's world and the held edited world. A snapshot written
/// before open scenes existed opens the start scene's file.
#[test]
fn the_open_scene_lasts_across_play_stop_and_a_snapshots_restore() {
    let dir = Scratch::new("open-scene-kept");
    project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    let made = apply(&mut cx, &mut stack, "agent", vec![create()]);
    let edited = cx.scene.scenes.open.clone();
    stack.play(&mut cx, 0);
    assert_eq!(cx.scene.scenes.open, edited);
    let copied = apply(&mut cx, &mut stack, "agent", vec![create()]);
    let played = cx.scene.scenes.open.clone();
    assert_eq!(played.made, sorted([&made[..], &copied[..]].concat()));
    let run = Run::Held {
        world: Box::new(cx.dev.edited.as_ref().expect("held").world.clone()),
        scenes: cx.scene.scenes.files.clone(),
        open: edited.clone(),
        ticks: 0,
    };
    let of = snapshot::Of {
        world: cx.world(),
        scenes: &cx.scene.scenes.files,
        cached: &cx.scene.scenes.cached,
        open: &played,
        scripts: &[],
        mods: &[],
        seen: None,
        took: false,
        sent: false,
        exposure: None,
    };
    let text = snapshot::write(&of, &run, "Tested", &[], 3).expect("written");
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(
        cx.scene.scenes.open, played,
        "what the copy made passed through"
    );
    let restore = |file: &[u8]| {
        let mut restored = Context::seeded(6)
            .project(&dir.0)
            .expect("the project reads");
        let snapshot = Snapshot::parse(file.to_vec(), "kept".to_owned(), "Tested");
        let snapshot = snapshot.expect("read");
        let restoring = Stack::default().restore(&mut restored, &snapshot, true);
        restoring.expect("restored");
        restored
    };
    let restored = restore(&text);
    assert_eq!(restored.scene.scenes.open, played);
    assert_eq!(
        restored.dev.edited.as_ref().map(|held| &held.open),
        Some(&edited)
    );
    // The file without its `open` lines, as written before snapshots held the open scene. A
    // world's bytes are copied whole after their `world` line.
    let mut older = Vec::new();
    let mut rest = &text[..];
    while !rest.is_empty() {
        let end = rest.iter().position(|&byte| byte == b'\n');
        let (line, after) = rest.split_at(end.map_or(rest.len(), |end| end + 1));
        rest = after;
        if line.starts_with(b"open ") {
            continue;
        }
        older.extend_from_slice(line);
        let count = std::str::from_utf8(line).ok().and_then(|line| {
            let counts = line.trim_end().strip_prefix("world ")?;
            counts.split(' ').next()?.parse::<usize>().ok()
        });
        if let Some(count) = count {
            let (bytes, after) = rest.split_at(count + 1);
            older.extend_from_slice(bytes);
            rest = after;
        }
    }
    let restored = restore(&older);
    let start = Open {
        author: Some("scenes/main.ron".to_owned()),
        made: Vec::new(),
        edited: false,
    };
    assert_eq!(restored.scene.scenes.open, start);
    assert_eq!(
        restored.dev.edited.as_ref().map(|held| &held.open),
        Some(&start)
    );
}

/// Writes `sent`'s snapshot of a run doing `run`, and restores it into a run of the project in
/// `dir` serving a tool API, as from another run's world.
fn restored_from(dir: &Path, sent: &Context, run: &Run) -> Context {
    let of = snapshot::Of {
        world: sent.world(),
        scenes: &sent.scene.scenes.files,
        cached: &sent.scene.scenes.cached,
        open: &sent.scene.scenes.open,
        scripts: &[],
        mods: &[],
        seen: None,
        took: true,
        sent: false,
        exposure: None,
    };
    let text = snapshot::write(&of, run, "Tested", &[], 3).expect("written");
    let from = "another run's world".to_owned();
    let snapshot = Snapshot::parse(text, from, "Tested").expect("read");
    let mut cx = Context::seeded(6).project(dir).expect("the project reads");
    let restoring = Stack::default().restore(&mut cx, &snapshot, true);
    restoring.expect("restored");
    cx
}

/// Scene files that come with another run's world take their paths from their authors, under the
/// run's own asset root.
///
/// Here a snapshot's scene files are at a path outside the project, as a host's or a server's world
/// may name. Restored, the open scene's file is the project's `scenes/main.ron`, in the world that
/// plays and in the world as edited held aside. A save of either writes there alone. A file whose
/// author isn't a scene name gets the empty path, which names no file.
#[test]
fn scene_files_from_another_run_take_their_paths_from_their_authors() {
    let dir = Scratch::new("scene-paths-from-authors");
    project(&dir.0, 1);
    let main = dir.0.join("scenes").join("main.ron");
    let loaded = fs::read_to_string(&main).expect("the start scene");
    let elsewhere = Scratch::new("scene-paths-elsewhere");
    fs::create_dir_all(&elsewhere.0).expect("a directory");
    let aimed = elsewhere.0.join("aimed.ron");
    let mut sent = started(&dir.0);
    let scenes = &mut sent.scene.scenes;
    for file in scenes.files.iter_mut().chain(&mut scenes.cached) {
        file.path.clone_from(&aimed);
    }
    let (outside, empty) = ("../aimed.ron".to_owned(), "(entities: {})\n".to_owned());
    let outside = SceneFile::new(aimed.clone(), outside, empty);
    scenes.cached.push(outside);
    let held = Run::Held {
        world: Box::new(sent.world().clone()),
        scenes: sent.scene.scenes.files.clone(),
        open: sent.scene.scenes.open.clone(),
        ticks: 0,
    };
    for run in [Run::Stopped, held] {
        save(&main, &loaded, 0);
        let mut cx = restored_from(&dir.0, &sent, &run);
        open_scene::save(&mut cx, None, false).expect("saved");
        assert!(!aimed.exists(), "a save outside the project");
        let edited = cx.dev.edited.iter().flat_map(|edited| &edited.scenes);
        let files = cx.scene.scenes.files.iter().chain(&cx.scene.scenes.cached);
        for file in files.chain(edited) {
            let path = match file.author.as_str() {
                "scenes/main.ron" => main.as_path(),
                _ => Path::new(""),
            };
            assert_eq!(file.path, path, "{}", file.author);
        }
    }
}

/// A save writes only into the project's scenes folders, wherever the open scene's file is.
///
/// Here another run's world opens `src/main.rs`, a file of the project outside them, as last
/// applied with that file's text. Restored, its save is refused (`scene.bad_path`), and the file
/// stays as it was.
#[test]
fn a_save_writes_only_into_the_project_s_scenes_folders() {
    let dir = Scratch::new("scene-save-in-folders");
    project(&dir.0, 1);
    fs::create_dir_all(dir.0.join("src")).expect("a directory");
    let source = dir.0.join("src").join("main.rs");
    let code = "fn main() {}\n";
    fs::write(&source, code).expect("written");
    let mut sent = started(&dir.0);
    let file = SceneFile::new(source.clone(), "src/main.rs".to_owned(), code.to_owned());
    sent.scene.scenes.files = vec![file.clone()];
    sent.scene.scenes.cached.push(file);
    sent.scene.scenes.open.author = Some("src/main.rs".to_owned());
    let mut cx = restored_from(&dir.0, &sent, &Run::Stopped);
    let refused = open_scene::save(&mut cx, None, false).err();
    assert_eq!(fs::read_to_string(&source).expect("the source"), code);
    assert_eq!(
        refused.map(|error| error.code().as_str()),
        Some("scene.bad_path")
    );
}

/// A scene file outside the asset root applies its saves, though no scene change can name it.
///
/// Its author is its path as given, which isn't a scene name. So the save keeps no text for scene
/// changes, which would be refused (`scene.bad_path`).
#[test]
fn a_scene_file_outside_the_asset_root_applies_its_saves() {
    let dir = Scratch::new("scene-outside-root");
    let elsewhere = Scratch::new("scene-outside-root-file");
    fs::create_dir_all(&elsewhere.0).expect("a directory");
    let path = elsewhere.0.join("level.ron");
    let mut file = World::seeded(1);
    let a = file.spawn(Transform::IDENTITY);
    save(&path, &file.save_scene(&[a]).expect("saved"), 0);
    let mut cx = Context::seeded(2).root(&dir.0);
    let roots = cx.load_scene_file(&path).expect("loaded");
    let author = cx.scene.scenes.files[0].author.clone();
    let moved = Transform {
        translation: DVec3::new(1.0, 2.0, 3.0),
        ..Transform::IDENTITY
    };
    file.insert(a, moved).expect("alive");
    let text = file.save_scene(&[a]).expect("saved");
    let edit = &mut |cx: &mut Context, edit| cx.apply_edit(edit);
    super::apply_save(&mut cx, edit, &author, text, Holds::default()).expect("applied");
    assert_eq!(*cx.world().get::<Transform>(roots[0]).expect("one"), moved);
}

/// Unsaved is compared in canonical form, so a hand-written file isn't unsaved as loaded.
///
/// Unsaved is found again after an edit or another tick, and kept otherwise. A file whose text as
/// last applied no longer loads is unsaved.
#[test]
fn unsaved_compares_canonically_and_is_kept_until_the_world_as_edited_changes() {
    let dir = Scratch::new("open-scene-unsaved");
    let (_, ids) = project(&dir.0, 1);
    let main = dir.0.join("scenes").join("main.ron");
    let id = ids[0];
    let transform = "Transform: (scale: (1, 1, 1), rotation: (0, 0, 0, 1), translation: (0, 0, 0))";
    let loose = format!("// Written by hand.\n(entities: {{\"{id}\": ({transform})}})");
    save(&main, &loose, 0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    assert!(!open_scene::unsaved(&mut cx, 0), "as loaded");
    apply(&mut cx, &mut stack, "agent", vec![set_x(id, 1.0)]);
    assert!(open_scene::unsaved(&mut cx, 0), "found again after an edit");
    let entity = cx.world().entity(id).expect("alive");
    cx.world_mut()
        .insert(entity, Transform::IDENTITY)
        .expect("alive");
    assert!(open_scene::unsaved(&mut cx, 0), "kept");
    assert!(
        !open_scene::unsaved(&mut cx, 1),
        "found again at another tick"
    );
    cx.scene.scenes.files[0].text = format!("(entities: {{\"{id}\": (Gone: ())}})\n").into();
    cx.scene.scenes.changed();
    assert!(
        open_scene::unsaved(&mut cx, 1),
        "a text that no longer loads"
    );
}
/// A tick's change makes the open scene unsaved but not edited.
///
/// An author's apply makes it edited, and so does a copy's apply passing through. A script reload,
/// a renewal, another scene file's save, and a play and its stop leave it as found. A save, the
/// open scene's file applying, and New clear it.
#[test]
fn edited_is_set_by_authors_edits_alone_and_cleared_by_saves() {
    let dir = Scratch::new("open-scene-edited");
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    assert!(!cx.scene.scenes.open.edited, "as loaded");
    // What a tick's physics does: the world changes, with no edit.
    let entity = cx.world().entity(ids[0]).expect("alive");
    cx.world_mut()
        .insert(
            entity,
            Transform {
                translation: [3.0, 0.0, 0.0].into(),
                ..Transform::IDENTITY
            },
        )
        .expect("alive");
    cx.scene.scenes.changed();
    assert!(open_scene::unsaved(&mut cx, 1), "unsaved");
    assert!(!cx.scene.scenes.open.edited, "but no author's edit");
    apply(&mut cx, &mut stack, "agent", vec![set_x(ids[0], 5.0)]);
    assert!(cx.scene.scenes.open.edited, "an author's apply");
    // Edits of no author of the open scene's.
    let script = Edit::Script {
        path: "scripts/none.luau".to_owned(),
        text: "return 1".to_owned(),
    };
    let _ = cx.apply_edit(script);
    cx.apply_edit(Edit::Renew).expect("renewed");
    let other = "(entities: {\n})\n".to_owned();
    let path = dir.0.join("scenes/other.ron");
    cx.scene.scenes.loaded(SceneFile::new(
        path,
        "scenes/other.ron".to_owned(),
        other.clone(),
    ));
    let saved = super::apply_save(
        &mut cx,
        &mut |cx, edit| cx.apply_edit(edit),
        "scenes/other.ron",
        other,
        Holds::default(),
    );
    saved.expect("applied");
    assert!(cx.scene.scenes.open.edited, "kept by others' edits");
    // A play and its stop bring back the world as edited's, no matter what the copy's edits did.
    stack.play(&mut cx, 1);
    stack.stop(&mut cx);
    assert!(cx.scene.scenes.open.edited, "kept across a play");
    open_scene::save(&mut cx, None, false).expect("saved");
    assert!(!cx.scene.scenes.open.edited, "a save clears it");
    stack.play(&mut cx, 1);
    apply(&mut cx, &mut stack, "agent", vec![set_x(ids[0], 7.0)]);
    let edited = cx.dev.edited.as_ref();
    assert!(
        edited.is_some_and(|edited| edited.open.edited),
        "passed through"
    );
    stack.stop(&mut cx);
    assert!(
        cx.scene.scenes.open.edited,
        "the copy's edit passed through"
    );
    open_scene::save(&mut cx, None, false).expect("saved");
    apply(&mut cx, &mut stack, "agent", vec![set_x(ids[0], 6.0)]);
    assert!(cx.scene.scenes.open.edited);
    let text = cx.scene.scenes.files[0].text.to_string();
    save(&dir.0.join("scenes/main.ron"), "(entities: {", 2);
    look_now(&mut cx, &mut stack);
    assert!(cx.scene.scenes.open.edited, "a refused save keeps the mark");
    let applied = super::apply_save(
        &mut cx,
        &mut |cx, edit| cx.apply_edit(edit),
        "scenes/main.ron",
        text,
        Holds::default(),
    );
    applied.expect("applied");
    assert!(!cx.scene.scenes.open.edited, "its file applied");
    apply(&mut cx, &mut stack, "agent", vec![set_x(ids[0], 8.0)]);
    open_scene::new(&mut cx, &mut stack).expect("emptied");
    assert!(!cx.scene.scenes.open.edited, "New clears it");
    assert!(cx.dev.reload.is_none(), "the old file's reload is past");
}

/// The world's own entity in [`world_project`]'s start scene, beside its `Cells`.
const OWN: u64 = 0xb0;

/// Like [`project`], but the start scene is a world of cells in `scenes/cells`, 10 units on a side.
///
/// The world has its own entity [`OWN`] at x 100 beside its `Cells`. Cells 0 to 2 along x each hold
/// an entity ([`id_of`]) at their middle, and cell 100 holds one at x 1005. Returns the scenes
/// folder.
fn world_project(dir: &Path) -> PathBuf {
    project(dir, 0);
    let scenes = dir.join("scenes");
    fs::create_dir_all(scenes.join("cells")).expect("a directory");
    let main = format!(
        "(\n    entities: {{\n        \"00000000000000a0\": (\n            Cells: (\n                \
             folder: \"scenes/cells\",\n                size: 10.0,\n            ),\n        ),\n{}",
        &cells_scene(&[(OWN, 100.0)])["(\n    entities: {\n".len()..]
    );
    save(&scenes.join("main.ron"), &main, 0);
    for cell in [0, 1, 2, 100] {
        let x = cell as f32 * 10.0 + 5.0;
        let text = cells_scene(&[(id_of(cell).get(), x)]);
        save(&scenes.join(format!("cells/{cell}_0_0.ron")), &text, 0);
    }
    scenes
}

/// Brings in `cx`'s world's cells near x 15, cells 0 to 2, as the look's viewpoint does while the
/// run is stopped.
fn bring_cells_in(cx: &mut Context) {
    look_at(cx, 15.0);
    cx.stream_stopped();
    cx.stream_stopped();
    assert_eq!(xs(cx.world()), [0, 1, 2]);
}

fn file_ids(path: &Path) -> Vec<u64> {
    let text = crate::ecs::read_scene(path).expect("read");
    let ids = World::scene_ids(&text).expect("a scene");
    ids.into_iter().map(EntityId::get).collect()
}

fn check_cell(path: &Path, expected: &[(u64, f64)]) {
    let text = crate::ecs::read_scene(path).expect("read");
    assert!(!text.contains("Streamed"), "{}", path.display());
    let loaded = load_transforms(&text);
    let actual: Vec<_> = World::scene_ids(&text)
        .expect("a scene")
        .into_iter()
        .map(|id| (id.get(), x(&loaded, id)))
        .collect();
    assert_eq!(actual, expected, "{}", path.display());
}

/// A world's save writes each changed cell's file.
///
/// Each streamed root, and a duplicate of one, goes in its cell's file without `Streamed`. The
/// world's file holds none of them, except one whose `Streamed` was taken away. An unchanged
/// cell's file isn't written. Unsaved follows.
#[test]
fn a_world_s_save_writes_each_cell_s_file_as_its_entities_stand() {
    let dir = Scratch::new("open-scene-world-save");
    let scenes = world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    // Attached, as a run's is. A run's world changes between ticks only through the engine.
    stack.attach(&mut cx).expect("loaded");
    bring_cells_in(&mut cx);
    assert!(!open_scene::unsaved(&mut cx, 0), "as loaded");
    let cell = |x: i32| scenes.join(format!("cells/{x}_0_0.ron"));
    let far = crate::ecs::read_scene(&cell(100)).expect("read");
    let operations = vec![set_x(id_of(1), 16.0), set_x(id_of(0), 25.0)];
    apply(&mut cx, &mut stack, "agent", operations);
    assert!(open_scene::unsaved(&mut cx, 0));
    open_scene::save(&mut cx, None, false).expect("saved");
    assert!(!open_scene::unsaved(&mut cx, 0), "saved");
    let [zero, one, two] = [0, 1, 2].map(|x| id_of(x).get());
    check_cell(&cell(0), &[]);
    check_cell(&cell(1), &[(one, 16.0)]);
    check_cell(&cell(2), &[(zero, 25.0), (two, 25.0)]);
    assert_eq!(file_ids(&scenes.join("main.ron")), [0xa0, OWN]);
    assert_eq!(
        crate::ecs::read_scene(&cell(100)).expect("read"),
        far,
        "out"
    );
    let duplicate = Operation::Duplicate {
        entity: id_of(1),
        copies: Vec::new(),
    };
    let copy = apply(&mut cx, &mut stack, "agent", vec![duplicate])[0].get();
    let unstreamed = Operation::Remove {
        entity: id_of(2),
        component: "Streamed".into(),
    };
    apply(&mut cx, &mut stack, "agent", vec![unstreamed]);
    // A cell must keep an entity leaving it until the main file can take the entity in.
    let main = scenes.join("main.ron");
    let before = [&main, &cell(1), &cell(2)].map(|path| fs::read(path).expect("original"));
    let writable = fs::metadata(&main).expect("main").permissions();
    let mut locked = writable.clone();
    locked.set_readonly(true);
    fs::set_permissions(&main, locked).expect("lock");
    let failed = open_scene::save(&mut cx, None, false);
    fs::set_permissions(&main, writable).expect("unlock");
    assert_eq!(failed.expect_err("read only").code(), "scene.file");
    assert_eq!(
        [&main, &cell(1), &cell(2)].map(|path| fs::read(path).expect("unchanged")),
        before
    );
    assert!(open_scene::unsaved(&mut cx, 0));
    open_scene::save(&mut cx, None, false).expect("saved");
    let mut held = [(one, 16.0), (copy, 16.0)];
    held.sort_unstable_by_key(|&(id, _)| id);
    check_cell(&cell(1), &held);
    check_cell(&cell(2), &[(zero, 25.0)]);
    assert_eq!(file_ids(&scenes.join("main.ron")), [two, 0xa0, OWN]);
    assert!(!open_scene::unsaved(&mut cx, 0));
    // Into cell 3, which has no file: it comes in, and the save makes its file. That file holds
    // what the cell does from then on.
    apply(&mut cx, &mut stack, "agent", vec![set_x(id_of(1), 35.0)]);
    cx.stream_stopped();
    cx.stream_stopped();
    assert_eq!(xs(cx.world()), [0, 1, 2, 3]);
    open_scene::save(&mut cx, None, false).expect("saved");
    check_cell(&cell(1), &[(copy, 16.0)]);
    check_cell(&cell(3), &[(one, 35.0)]);
    assert!(!open_scene::unsaved(&mut cx, 0), "its file's");
    open_scene::save(&mut cx, None, false).expect("saved again");
}

/// An entity made as a copy plays, and saved in a cell's file, keeps its ID to itself: one made after
/// a stop, with that cell out, gets another. So the cell comes back in.
#[test]
fn an_entity_made_after_a_stop_takes_no_id_that_a_cell_s_file_holds() {
    let dir = Scratch::new("open-scene-world-same-id");
    world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("loaded");
    bring_cells_in(&mut cx);
    let child = |parent| Operation::Create {
        entity: None,
        parent,
        components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
    };
    stack.play(&mut cx, 0);
    let first = apply(&mut cx, &mut stack, "gg", vec![child(Some(id_of(0)))])[0];
    open_scene::save(&mut cx, None, false).expect("saved");
    stack.stop(&mut cx);
    look_at(&mut cx, 9000.0);
    cx.stream_stopped();
    cx.stream_stopped();
    assert!(cx.world().entity(first).is_none(), "its cell is out");
    let second = apply(&mut cx, &mut stack, "gg", vec![child(None)])[0];
    assert_ne!(first, second);
    open_scene::save(&mut cx, None, false).expect("saved");
    look_at(&mut cx, 15.0);
    cx.stream_stopped();
    cx.stream_stopped();
    for id in [first, second, id_of(0)] {
        assert!(cx.world().entity(id).is_some(), "{id}");
    }
}

/// A root moved, as a copy plays, to a cell that has no file is in that cell once a save has made
/// the file. So a later edit that takes it out of the cell counts as unsaved, and a save takes it
/// out of the file.
#[test]
fn an_entity_leaves_the_cell_whose_file_a_save_made_as_a_copy_plays() {
    let one = id_of(1);
    let edits = [
        Operation::Delete { entity: one },
        Operation::Reparent {
            entity: one,
            parent: EntityId::new(OWN),
        },
        Operation::Remove {
            entity: one,
            component: "Streamed".into(),
        },
        set_x(one, 45.0),
    ];
    for edit in edits {
        let dir = Scratch::new("open-scene-world-moved-on");
        let scenes = world_project(&dir.0);
        let mut cx = started(&dir.0);
        let mut stack = Stack::default();
        stack.attach(&mut cx).expect("loaded");
        bring_cells_in(&mut cx);
        stack.play(&mut cx, 0);
        apply(&mut cx, &mut stack, "gg", vec![set_x(one, 35.0)]);
        open_scene::save(&mut cx, None, false).expect("saved");
        let cell = |x: i32| scenes.join(format!("cells/{x}_0_0.ron"));
        check_cell(&cell(3), &[(one.get(), 35.0)]);
        let said = format!("{edit:?}");
        apply(&mut cx, &mut stack, "gg", vec![edit]);
        assert!(open_scene::unsaved(&mut cx, 0), "{said}");
        open_scene::save(&mut cx, None, false).expect("saved");
        assert!(!open_scene::unsaved(&mut cx, 0), "{said}");
        check_cell(&cell(3), &[]);
    }
}

/// A streamed root saved as a prefab, then linked to it, saves in its cell's file as an instance.
///
/// The prefab lacks the `Streamed` that the root's cell gives it, which the root keeps.
#[test]
fn a_streamed_root_saved_as_a_prefab_saves_in_its_cell() {
    let dir = Scratch::new("open-scene-world-prefab");
    let scenes = world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("loaded");
    bring_cells_in(&mut cx);
    let one = id_of(1);
    let saved = cx.save_prefab(one, Some(Path::new("holder.prefab")));
    let prefab = saved.expect("saved").prefab;
    let text = fs::read_to_string(dir.0.join("holder.prefab")).expect("read");
    assert!(!text.contains("Streamed"), "{text}");
    let link = Operation::Link {
        entity: one,
        prefab,
    };
    apply(&mut cx, &mut stack, "gg", vec![link]);
    open_scene::save(&mut cx, None, false).expect("saved");
    let text = fs::read_to_string(scenes.join("cells/1_0_0.ron")).expect("read");
    assert!(text.contains("PrefabRoot"), "{text}");
    look_at(&mut cx, 9000.0);
    cx.stream_stopped();
    cx.stream_stopped();
    look_at(&mut cx, 15.0);
    cx.stream_stopped();
    cx.stream_stopped();
    let world = cx.world();
    let entity = world.entity(one).expect("in again");
    assert!(world.get::<crate::PrefabRoot>(entity).is_some());
    assert!(world.get::<crate::Streamed>(entity).is_some());
}

/// A copy that plays far from the cells the world as edited holds, its own gone out, leaves their
/// files' texts with that world across a restart. So a save writes them, and a cell's file saved
/// applies there, or is refused there, and says so.
#[test]
fn a_restart_as_a_world_plays_keeps_the_texts_of_the_cells_edited() {
    let dir = Scratch::new("open-scene-world-restart");
    let scenes = world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("loaded");
    bring_cells_in(&mut cx);
    apply(&mut cx, &mut stack, "agent", vec![set_x(id_of(1), 16.0)]);
    stack.play(&mut cx, 0);
    // No streaming source keeps the copy's cells in.
    cx.stream_cells();
    cx.confirm_scene();
    assert!(xs(cx.world()).is_empty());
    let file = snapshot_file(&cx);
    let file = Snapshot::parse(file, "kept".to_owned(), "Tested").expect("read");
    let mut cx = Context::seeded(6).project(&dir.0).expect("the project");
    let mut stack = Stack::default();
    stack.restore(&mut cx, &file, true).expect("restored");
    assert_eq!(open_scene::unsaved_cells(&mut cx, 0).len(), 1);
    open_scene::save(&mut cx, None, false).expect("saved");
    let cell = |x: i32| scenes.join(format!("cells/{x}_0_0.ron"));
    check_cell(&cell(1), &[(id_of(1).get(), 16.0)]);
    let logged = crate::testing::logged();
    let good = cells_scene(&[(id_of(0).get(), 7.0)]);
    let bad = good.replace("Transform:", "Unknown: (), Transform:");
    for (later, text, told) in [(2, bad, "reflect.unknown_type"), (4, good, "scene.applied")] {
        save(&cell(0), &text, later);
        look_now(&mut cx, &mut stack);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes.last().map(String::as_str), Some(told), "{codes:?}");
    }
    assert_eq!(x(held(&cx), id_of(0)), 7.0);
}

/// Made cells come in around the look's viewpoint while the run is stopped, and go out as they
/// came.
///
/// A save writes a made cell's file only once the cell changed, and that file stands for the cell
/// from then on. A root moved into a made cell that hasn't come in is refused until it has.
#[test]
fn a_world_s_save_writes_a_made_cell_s_file_once_it_changes() {
    use crate::cells::Cell;
    use gg_core::math::IVec3;

    let dir = Scratch::new("open-scene-world-made");
    let scenes = world_project(&dir.0);
    let mut cx = started(&dir.0);
    let [from, to] = [3, 100].map(|x| Cell(IVec3::new(x, 0, 0)));
    cx.make_cells("scenes/cells", from, to, |cell| {
        let x = cell.0.x;
        cells_scene(&[(0x100 + x as u64, x as f32 * 10.0 + 5.0)])
    });
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("loaded");
    let look = |cx: &mut Context, x: f32| {
        look_at(cx, x);
        cx.stream_stopped();
        cx.stream_stopped();
    };
    look(&mut cx, 15.0);
    // Within the look's radius of 512.
    assert_eq!(xs(cx.world()), (0..=52).collect::<Vec<_>>());
    assert!(!open_scene::unsaved(&mut cx, 0), "as made");
    let cell = |x: i32| scenes.join(format!("cells/{x}_0_0.ron"));
    let four = EntityId::new(0x104).expect("an ID");
    apply(&mut cx, &mut stack, "agent", vec![set_x(four, 46.0)]);
    assert!(open_scene::unsaved(&mut cx, 0));
    open_scene::save(&mut cx, None, false).expect("saved");
    assert!(!open_scene::unsaved(&mut cx, 0), "saved");
    check_cell(&cell(4), &[(0x104, 46.0)]);
    assert!(!cell(3).exists() && !cell(5).exists(), "as made");
    let state = cx.world().resource::<CellState>().expect("streamed");
    let saved = Cell(IVec3::new(4, 0, 0));
    assert!(
        !state.came_as.contains_key(&saved),
        "it came as the file no longer has it"
    );
    assert!(state.came_as.contains_key(&Cell(IVec3::new(5, 0, 0))));
    let list = cx.cells_read(true, 0).world.expect("a world of cells");
    let five = list.cells.iter().find(|at| at.cell == [5, 0, 0]);
    let five = five.expect("listed, as it's in");
    assert!(five.made && !five.file, "{five:?}");

    look(&mut cx, 5000.0);
    assert_eq!(xs(cx.world()), [0; 0], "each as it came, or as saved");
    look(&mut cx, 15.0);
    assert_eq!(x(cx.world(), four), 46.0, "as its file has it");

    // Into cell 80, made, which hasn't come in.
    apply(&mut cx, &mut stack, "agent", vec![set_x(id_of(0), 805.0)]);
    let refused = open_scene::save(&mut cx, None, false).expect_err("refused");
    assert_eq!(refused.code(), "scene.cell_out", "{refused:#}");
    assert!(!cell(80).exists());
    cx.stream_stopped();
    cx.stream_stopped();
    open_scene::save(&mut cx, None, false).expect("saved once it's in");
    check_cell(&cell(0), &[]);
    check_cell(&cell(80), &[(id_of(0).get(), 805.0), (0x150, 805.0)]);
}

/// A world's save is refused, writing nothing, for a cell's file saved since it last applied.
///
/// It's also refused for a root moved into a cell whose file hasn't come in, until it has. The
/// scene is unsaved meanwhile.
#[test]
fn a_world_s_save_is_refused_what_would_lose_a_cell_s_file() {
    let dir = Scratch::new("open-scene-world-refused");
    let scenes = world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    bring_cells_in(&mut cx);
    let main = scenes.join("main.ron");
    let text = crate::ecs::read_scene(&main).expect("read");
    let one = scenes.join("cells/1_0_0.ron");
    let theirs = cells_scene(&[(id_of(1).get(), 17.0)]);
    save(&one, &theirs, 2);
    apply(&mut cx, &mut stack, "agent", vec![set_x(id_of(1), 16.0)]);
    let refused = open_scene::save(&mut cx, None, false).expect_err("refused");
    assert_eq!(refused.code(), "scene.changed", "{refused:#}");
    assert_eq!(crate::ecs::read_scene(&one).expect("read"), theirs);
    assert_eq!(
        crate::ecs::read_scene(&main).expect("read"),
        text,
        "nothing written"
    );
    save(&one, &cells_scene(&[(id_of(1).get(), 15.0)]), 4);
    apply(&mut cx, &mut stack, "agent", vec![set_x(id_of(0), 1004.0)]);
    let refused = open_scene::save(&mut cx, None, false).expect_err("refused");
    assert_eq!(refused.code(), "scene.cell_out", "{refused:#}");
    assert!(open_scene::unsaved(&mut cx, 0));
    check_cell(&scenes.join("cells/0_0_0.ron"), &[(id_of(0).get(), 5.0)]);
    check_cell(&one, &[(id_of(1).get(), 15.0)]);
    // One frame notes it coming, the next brings it in.
    cx.stream_stopped();
    cx.stream_stopped();
    assert_eq!(xs(cx.world()), [0, 1, 2, 100], "the root's cell came in");
    open_scene::save(&mut cx, None, false).expect("saved");
    check_cell(&scenes.join("cells/0_0_0.ron"), &[]);
    check_cell(&one, &[(id_of(1).get(), 16.0)]);
    check_cell(
        &scenes.join("cells/100_0_0.ron"),
        &[(id_of(0).get(), 1004.0), (id_of(100).get(), 1005.0)],
    );
    assert!(!open_scene::unsaved(&mut cx, 0));
}

/// A save writes nothing outside the scenes folders. An invalid folder prevents listing
/// individual cells. A valid project path outside those folders leaves each cell unsaved.
#[test]
fn a_world_s_save_writes_no_cell_outside_the_scenes_folders() {
    use crate::cells::Cell;
    use gg_core::math::IVec3;

    let beside = format!("gg-open-scene-world-outside-cells-{}", std::process::id());
    let cells = [0, 1, 2].map(|x| Cell(IVec3::new(x, 0, 0)));
    for (folder, expected) in [
        (format!("../{beside}"), &[][..]),
        ("src".into(), &cells[..]),
    ] {
        let dir = Scratch::new("open-scene-world-src");
        let scenes = world_project(&dir.0);
        let outside = Scratch(dir.0.join(&folder));
        fs::create_dir_all(&outside.0).expect("a directory");
        let mut cx = started(&dir.0);
        let mut stack = Stack::default();
        stack.attach(&mut cx).expect("loaded");
        bring_cells_in(&mut cx);
        let main = scenes.join("main.ron");
        let before = crate::ecs::read_scene(&main).expect("read");
        let change = Operation::Set {
            entity: EntityId::new(0xa0).expect("an ID"),
            component: "Cells".into(),
            path: "folder".to_owned(),
            value: Value::String(folder.clone()),
        };
        apply(
            &mut cx,
            &mut stack,
            "agent",
            vec![set_x(id_of(1), 16.0), change],
        );
        let refused = open_scene::save(&mut cx, None, false).expect_err("refused");
        assert_eq!(refused.code(), "scene.bad_path", "{folder}");
        assert!(
            fs::read_dir(&outside.0).expect("listed").next().is_none(),
            "{folder}"
        );
        assert_eq!(
            crate::ecs::read_scene(&main).expect("read"),
            before,
            "{folder}"
        );
        assert!(open_scene::unsaved(&mut cx, 0), "{folder}");
        assert_eq!(open_scene::unsaved_cells(&mut cx, 0), expected, "{folder}");
    }
}

/// New and open from a world leave none of its cells' entities, and its cells' state empty.
#[test]
fn new_and_open_from_a_world_leave_none_of_its_cells() {
    let dir = Scratch::new("open-scene-world-new");
    world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    bring_cells_in(&mut cx);
    let streamed = |cx: &Context| cx.world().query::<&crate::Streamed>().count();
    assert_eq!(streamed(&cx), 3);
    open_scene::new(&mut cx, &mut stack).expect("emptied");
    assert_eq!(streamed(&cx), 0);
    let state = cx.world().resource::<CellState>();
    assert!(state.is_none_or(CellState::is_empty));
    let main = open_scene::resolve(&cx, Path::new("scenes/main.ron"), true).expect("found");
    let opening = open_scene::check_open(&mut cx, main, 0, true).expect("opens");
    open_scene::open(&mut cx, &mut stack, opening).expect("opened");
    bring_cells_in(&mut cx);
    let main = open_scene::resolve(&cx, Path::new("scenes/main.ron"), true).expect("found");
    let opening = open_scene::check_open(&mut cx, main, 0, true).expect("opens again");
    open_scene::open(&mut cx, &mut stack, opening).expect("opened again");
    assert_eq!(streamed(&cx), 0, "until they come in");
    assert!(xs(cx.world()).is_empty());
}

/// A saved cell file applies to its cell in like the open scene's file.
///
/// - It applies as an edit of its own, which an undo takes back.
/// - A root it adds streams. So does an entity it makes a root once a prefab dropped the part that
///   held it.
/// - A cell file made since brings its cell in.
/// - One saved while a copy plays applies to the world as edited too.
#[test]
fn a_cell_s_file_saved_applies_to_its_cell_in() {
    let dir = Scratch::new("open-scene-world-watch");
    let scenes = world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    bring_cells_in(&mut cx);
    look_now(&mut cx, &mut stack);
    let one = scenes.join("cells/1_0_0.ron");
    let added = 0x20;
    save(
        &one,
        &cells_scene(&[(id_of(1).get(), 17.0), (added, 12.0)]),
        2,
    );
    look_now(&mut cx, &mut stack);
    assert_eq!(x(cx.world(), id_of(1)), 17.0);
    let added = EntityId::new(added).expect("an ID");
    let entity = cx.world().entity(added).expect("added");
    assert!(cx.world().get::<crate::Streamed>(entity).is_some());
    assert!(!open_scene::unsaved(&mut cx, 0), "as its file has it");
    let undo = Edit::Undo {
        author: "scenes/cells/1_0_0.ron".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo);
    assert_eq!(x(cx.world(), id_of(1)), 15.0, "taken back");
    assert!(cx.world().entity(added).is_none());
    let three = scenes.join("cells/3_0_0.ron");
    save(&three, &cells_scene(&[(id_of(3).get(), 35.0)]), 2);
    look_now(&mut cx, &mut stack);
    cx.stream_stopped();
    cx.stream_stopped();
    assert_eq!(xs(cx.world()), [0, 1, 2, 3], "its file made since");
    let lamp = dir.0.join("lamp.prefab");
    save(&lamp, &prefab(&[(0xa1, None), (0xb2, Some(0xa1))]), 0);
    let two = |parent: &str| {
        let at = "Transform: (translation: (25.0, 0.0, 0.0))";
        let lamp = format!("\"0000000000000030\": (PrefabRoot: (\"lamp.prefab\"), {at}),\n");
        let held = format!("\"0000000000000031\": ({parent}{at}),\n");
        cells_scene(&[(id_of(2).get(), 25.0)]).replace("    },\n)", &(lamp + &held + "},\n)"))
    };
    let path = scenes.join("cells/2_0_0.ron");
    let under = format!("Parent: (\"{}\"), ", part(0x30, 0xb2));
    save(&path, &two(&under), 2);
    look_now(&mut cx, &mut stack);
    let linked = cx.world().assets().prefab("lamp.prefab").expect("loaded");
    cx.reload_prefab(linked, &lamp, prefab(&[(0xa1, None)]), false);
    save(&path, &two(""), 4);
    look_now(&mut cx, &mut stack);
    let held = EntityId::new(0x31).expect("an ID");
    let held = cx.world().entity(held).expect("kept");
    assert_eq!(cx.world().parent(held).expect("alive"), None);
    assert!(cx.world().get::<crate::Streamed>(held).is_some());
    stack.play(&mut cx, 0);
    save(&one, &cells_scene(&[(id_of(1).get(), 18.0)]), 4);
    look_now(&mut cx, &mut stack);
    assert_eq!(x(cx.world(), id_of(1)), 18.0, "the copy");
    assert_eq!(stack.stop(&mut cx), Some(0));
    assert_eq!(x(cx.world(), id_of(1)), 18.0, "the world as edited");
    look_now(&mut cx, &mut stack);
    assert_eq!(x(cx.world(), id_of(1)), 18.0, "the world as edited");
}

/// Multi-author edits, creates, deletes and no-ops undone back to the saved state report
/// `unsaved == false` both stopped and while a copy plays.
#[test]
fn multi_author_edits_and_undos_return_unsaved_to_false() {
    let dir = Scratch::new("open-scene-multi-author-undo");
    let (_, ids) = project(&dir.0, 4);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    assert!(!open_scene::unsaved(&mut cx, 0));

    let undo = |cx: &mut Context, stack: &mut Stack, author: &str| {
        client(
            cx,
            stack,
            Edit::Undo {
                author: author.to_owned(),
                force: false,
            },
        );
    };

    // Stopped: interleaved edits by four authors.
    apply(&mut cx, &mut stack, "alice", vec![set_x(ids[0], 3.0)]);
    assert!(open_scene::unsaved(&mut cx, 0), "alice's edit");
    apply(&mut cx, &mut stack, "bob", vec![set_x(ids[1], 7.0)]);
    assert!(open_scene::unsaved(&mut cx, 0), "bob's edit behind alice's");
    // No-op edit on ids[2] (already 0.0).
    apply(&mut cx, &mut stack, "carol", vec![set_x(ids[2], 0.0)]);
    assert!(open_scene::unsaved(&mut cx, 0));
    // Undoing alice's witness must still see bob's dirty entity!
    undo(&mut cx, &mut stack, "alice");
    assert!(
        open_scene::unsaved(&mut cx, 0),
        "bob's edit still makes the scene unsaved"
    );
    // Create + undo, delete + undo while bob's edit is active.
    apply(&mut cx, &mut stack, "dave", vec![create()]);
    assert!(open_scene::unsaved(&mut cx, 0));
    undo(&mut cx, &mut stack, "dave");
    assert!(open_scene::unsaved(&mut cx, 0));
    apply(
        &mut cx,
        &mut stack,
        "dave",
        vec![Operation::Delete { entity: ids[3] }],
    );
    assert!(open_scene::unsaved(&mut cx, 0));
    undo(&mut cx, &mut stack, "dave");
    assert!(open_scene::unsaved(&mut cx, 0));

    // Once bob undoes, every entity matches baseline again.
    undo(&mut cx, &mut stack, "bob");
    assert!(
        !open_scene::unsaved(&mut cx, 0),
        "undone back to saved state"
    );
    assert!(cx.scene.scenes.open.edited, "edited flag stays true");

    // Playing copy: pass-through edits + copy-only tick mutations.
    stack.play(&mut cx, 10);
    assert!(!open_scene::unsaved(&mut cx, 10));
    let copy_entity = cx.world().entity(ids[0]).expect("alive");
    cx.world_mut()
        .insert(
            copy_entity,
            Transform {
                translation: DVec3::splat(99.0),
                ..Transform::IDENTITY
            },
        )
        .expect("alive");
    assert!(
        !open_scene::unsaved(&mut cx, 11),
        "copy's tick mutations don't dirty the world as edited"
    );
    apply(&mut cx, &mut stack, "alice", vec![set_x(ids[1], 11.0)]);
    assert!(open_scene::unsaved(&mut cx, 12));
    apply(&mut cx, &mut stack, "bob", vec![set_x(ids[2], 22.0)]);
    assert!(open_scene::unsaved(&mut cx, 13));
    undo(&mut cx, &mut stack, "alice");
    assert!(open_scene::unsaved(&mut cx, 14), "bob's pass-through stays");
    undo(&mut cx, &mut stack, "bob");
    assert!(
        !open_scene::unsaved(&mut cx, 15),
        "all pass-through edits undone"
    );
}

/// While playing from start (`edited == None`) on a 50,000-entity scene, steady-state `unsaved`
/// checks run in O(1) (`< 50 µs` in release, `< 500 µs` in unoptimized debug) both when dynamic
/// game entities spawn/move/despawn and when all 50,000 owned entities mutate each tick.
#[test]
fn playing_from_start_checks_50000_entities_in_microseconds() {
    use gg_world::WorldInternal;
    use std::time::Instant;

    let dir = Scratch::new("open-scene-50k-bench");
    let (_, ids) = project(&dir.0, 50_000);
    let mut cx = started(&dir.0);
    assert!(cx.dev.edited.is_none());
    // Initial baseline build.
    assert!(!open_scene::unsaved(&mut cx, 0));

    let budget = if cfg!(debug_assertions) {
        Duration::from_micros(500)
    } else {
        Duration::from_micros(50)
    };

    // Case 1: 50,000 static owned entities + dynamic bullets spawning, moving and despawning.
    let mut bullets = Vec::new();
    let mut samples_clean = Vec::new();
    for tick in 1..=17 {
        cx.world_mut().advance();
        for gone in bullets.drain(..) {
            cx.world_mut().despawn(gone).expect("alive");
        }
        for i in 0..32 {
            let b = cx.world_mut().spawn(Transform {
                translation: DVec3::new(f64::from(i), f64::from(tick as u32), 0.0),
                ..Transform::IDENTITY
            });
            bullets.push(b);
        }
        let t0 = Instant::now();
        let dirty = open_scene::unsaved(&mut cx, tick);
        samples_clean.push(t0.elapsed());
        assert!(!dirty, "dynamic game spawns aren't owned");
    }
    samples_clean.sort_unstable();
    let median_clean = samples_clean[samples_clean.len() / 2];
    assert!(
        median_clean < budget,
        "50k clean playing check took {median_clean:?} (budget {budget:?})"
    );

    // Case 2: all 50,000 owned entities mutating every tick; dirty witness short-circuits in O(1).
    let mut samples_dirty = Vec::new();
    for tick in 18..=34 {
        cx.world_mut().advance();
        let offset = tick as f64;
        cx.world_mut()
            .query_mut::<&mut Transform>()
            .for_each(|t| t.translation.x = offset);
        let t0 = Instant::now();
        let dirty = open_scene::unsaved(&mut cx, tick);
        samples_dirty.push(t0.elapsed());
        assert!(dirty);
    }
    samples_dirty.sort_unstable();
    let median_dirty = samples_dirty[samples_dirty.len() / 2];
    assert!(
        median_dirty < budget,
        "50k dirty playing check took {median_dirty:?} (budget {budget:?})"
    );
    let _ = ids;
}

/// Editing individual cells in a many-cell world marks only the touched cells unsaved and clears
/// them as each author undoes.
#[test]
fn editing_individual_cells_among_many_tracks_and_undoes_only_touched_cells() {
    use crate::cells::Cell;
    use gg_core::math::IVec3;

    let dir = Scratch::new("open-scene-many-cells");
    world_project(&dir.0);
    let mut cx = started(&dir.0);
    let [from, to] = [3, 60].map(|x| Cell(IVec3::new(x, 0, 0)));
    cx.make_cells("scenes/cells", from, to, |cell| {
        let x = cell.0.x;
        cells_scene(&[(0x200 + x as u64, x as f32 * 10.0 + 5.0)])
    });
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("loaded");
    look_at(&mut cx, 250.0);
    cx.stream_stopped();
    cx.stream_stopped();
    assert!(xs(cx.world()).len() >= 50);
    assert!(!open_scene::unsaved(&mut cx, 0));
    assert!(open_scene::unsaved_cells(&mut cx, 0).is_empty());

    let c12 = EntityId::new(0x200 + 12).expect("an ID");
    let c37 = EntityId::new(0x200 + 37).expect("an ID");
    apply(&mut cx, &mut stack, "alice", vec![set_x(c37, 376.0)]);
    assert_eq!(
        open_scene::unsaved_cells(&mut cx, 0),
        [Cell(IVec3::new(37, 0, 0))]
    );
    apply(&mut cx, &mut stack, "bob", vec![set_x(c12, 126.0)]);
    assert_eq!(
        open_scene::unsaved_cells(&mut cx, 0),
        [Cell(IVec3::new(12, 0, 0)), Cell(IVec3::new(37, 0, 0))]
    );
    client(
        &mut cx,
        &mut stack,
        Edit::Undo {
            author: "alice".to_owned(),
            force: false,
        },
    );
    assert_eq!(
        open_scene::unsaved_cells(&mut cx, 0),
        [Cell(IVec3::new(12, 0, 0))]
    );
    client(
        &mut cx,
        &mut stack,
        Edit::Undo {
            author: "bob".to_owned(),
            force: false,
        },
    );
    assert!(!open_scene::unsaved(&mut cx, 0));
    assert!(open_scene::unsaved_cells(&mut cx, 0).is_empty());
}

/// `gg-watch` (`HotReload`) watches `.ron` scene files and cells folders off the main thread while
/// `SceneFile` shares a single `Arc<str>` allocation across `files`, `cached` and `Edited`.
#[test]
fn hot_reload_watches_ron_scenes_and_cells_with_single_shared_text() {
    use std::sync::Arc;
    use std::thread;
    use std::time::Instant;

    let dir = Scratch::new("open-scene-hot-reload-ron");
    let scenes = world_project(&dir.0);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    bring_cells_in(&mut cx);

    // Single-copy text across `files`, `cached` and `Edited`.
    let main_file = &cx.scene.scenes.files[0];
    let main_cached = cx
        .scene
        .scenes
        .cached
        .iter()
        .find(|file| file.author == main_file.author)
        .expect("cached");
    assert!(Arc::ptr_eq(&main_file.text, &main_cached.text));
    stack.play(&mut cx, 0);
    let edited = cx.dev.edited.as_ref().expect("playing copy");
    assert!(Arc::ptr_eq(
        &cx.scene.scenes.files[0].text,
        &edited.scenes[0].text
    ));
    stack.stop(&mut cx);

    cx.start_assets(true, false);
    sync_watch(&mut cx, &mut stack);

    // Edit `scenes/cells/1_0_0.ron` and add `scenes/cells/3_0_0.ron` on disk; let `gg-watch`
    // pick up both without calling `look_now`.
    let one = scenes.join("cells/1_0_0.ron");
    let three = scenes.join("cells/3_0_0.ron");
    save(&one, &cells_scene(&[(id_of(1).get(), 19.0)]), 2);
    save(&three, &cells_scene(&[(id_of(3).get(), 35.0)]), 2);
    let written_at = SystemTime::now();

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.take_reloaded(false);
        sync_watch(&mut cx, &mut stack);
        let applied_cell = (x(cx.world(), id_of(1)) - 19.0).abs() < f64::EPSILON;
        let listed_three = cx
            .scene
            .cells
            .listed
            .iter()
            .find(|(folder, _)| folder == "scenes/cells")
            .is_some_and(|(_, cells)| cells.iter().any(|cell| cell.0.x == 3));
        if applied_cell && listed_three && cx.assets_looked().is_some_and(|at| at >= written_at) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "gg-watch didn't reload .ron scene and cells folder in time"
        );
        thread::sleep(Duration::from_millis(20));
    }
    cx.stream_stopped();
    cx.stream_stopped();
    assert_eq!(xs(cx.world()), [0, 1, 2, 3]);

    // A cell's file that goes while the folder isn't watched, as in a session, is unlisted once it
    // is again.
    let hot_reload = cx.dev.hot_reload.as_mut().expect("the watch");
    hot_reload.sync_cells(None);
    fs::remove_file(&three).expect("a file to remove");
    for file in fs::read_dir(scenes.join("cells")).expect("the folder") {
        let file = File::options()
            .write(true)
            .open(file.expect("listed").path());
        let long_ago = SystemTime::now() - Duration::from_secs(3600);
        let stamped = file.expect("opened").set_modified(long_ago);
        stamped.expect("stamped");
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        sync_watch(&mut cx, &mut stack);
        cx.take_reloaded(false);
        let (_, cells) = &cx.scene.cells.listed[0];
        if cells.iter().all(|cell| cell.0.x != 3) {
            break;
        }
        assert!(Instant::now() < deadline, "the folder isn't listed again");
        thread::sleep(Duration::from_millis(20));
    }
}

/// A local snapshot preserves external scene files' paths while rooting project scenes under the
/// asset root; sent snapshots, took snapshots, and stacks that took another run's world enforce
/// rooting and clear external paths.
#[test]
fn local_snapshot_preserves_external_scene_paths_while_sent_and_took_root_them() {
    let dir = Scratch::new("scene-local-external");
    project(&dir.0, 1);
    let main = dir.0.join("scenes").join("main.ron");
    let elsewhere = Scratch::new("scene-local-external-file");
    fs::create_dir_all(&elsewhere.0).expect("a directory");
    let outside = elsewhere.0.join("outside.ron");
    let mut outside_world = World::seeded(9);
    let e = outside_world.spawn(Transform::IDENTITY);
    save(&outside, &outside_world.save_scene(&[e]).expect("saved"), 0);

    let mut saved = started(&dir.0);
    saved.load_scene_file(&outside).expect("external scene");
    let outside_author = saved
        .scene
        .scenes
        .files
        .iter()
        .find(|file| file.path == outside)
        .expect("external file recorded")
        .author
        .clone();
    assert!(!scene_name(&outside_author), "{outside_author}");

    // Local snapshot (`took: false`, not sent) preserves external `file.path` in both the playing
    // world and the held edited world, while rooting `scenes/main.ron` under `dir`.
    let held = Run::Held {
        world: Box::new(saved.world().clone()),
        scenes: saved.scene.scenes.files.clone(),
        open: saved.scene.scenes.open.clone(),
        ticks: 0,
    };
    let of_local = snapshot::Of {
        world: saved.world(),
        scenes: &saved.scene.scenes.files,
        cached: &saved.scene.scenes.cached,
        open: &saved.scene.scenes.open,
        scripts: &[],
        mods: &[],
        seen: None,
        took: false,
        sent: false,
        exposure: None,
    };
    let local_bytes = snapshot::write(&of_local, &held, "Tested", &[], 3).expect("written");
    let local_snap = Snapshot::parse(local_bytes, "local".to_owned(), "Tested").expect("read");
    let mut restored_local = Context::seeded(10).project(&dir.0).expect("project");
    Stack::default()
        .restore(&mut restored_local, &local_snap, true)
        .expect("restored");
    let find_path = |files: &[SceneFile], author: &str| {
        files
            .iter()
            .find(|file| file.author == author)
            .expect("present")
            .path
            .clone()
    };
    assert_eq!(
        find_path(&restored_local.scene.scenes.files, "scenes/main.ron"),
        main
    );
    assert_eq!(
        find_path(&restored_local.scene.scenes.files, &outside_author),
        outside,
        "local restore preserves external scene path"
    );
    let edited = restored_local.dev.edited.as_ref().expect("held world");
    assert_eq!(
        find_path(&edited.scenes, &outside_author),
        outside,
        "local restore preserves external scene path in held edited world"
    );

    // Sent snapshot (`Snapshot::sent`) enforces rooting and clears external paths.
    let sent_bytes = snapshot::write(&of_local, &Run::Playing, "Tested", &[], 3).expect("written");
    let sent_snap = Snapshot::sent(sent_bytes, "host".to_owned(), "Tested").expect("read");
    let mut restored_sent = Context::seeded(11).project(&dir.0).expect("project");
    Stack::default()
        .restore(&mut restored_sent, &sent_snap, true)
        .expect("restored");
    assert_eq!(
        find_path(&restored_sent.scene.scenes.files, "scenes/main.ron"),
        main
    );
    assert_eq!(
        find_path(&restored_sent.scene.scenes.files, &outside_author),
        PathBuf::new(),
        "sent snapshot clears external scene path"
    );

    // Took snapshot (`took: true`) also enforces rooting and clears external paths.
    let of_took = snapshot::Of {
        took: true,
        ..of_local
    };
    let took_bytes = snapshot::write(&of_took, &held, "Tested", &[], 3).expect("written");
    let took_snap = Snapshot::parse(took_bytes, "took".to_owned(), "Tested").expect("read");
    let mut restored_took = Context::seeded(12).project(&dir.0).expect("project");
    Stack::default()
        .restore(&mut restored_took, &took_snap, true)
        .expect("restored");
    assert_eq!(
        find_path(&restored_took.scene.scenes.files, &outside_author),
        PathBuf::new(),
        "took snapshot clears external scene path"
    );
    let edited_took = restored_took.dev.edited.as_ref().expect("held world");
    assert_eq!(
        find_path(&edited_took.scenes, &outside_author),
        PathBuf::new(),
        "took snapshot clears external scene path in held edited world"
    );
}

/// A scene file's save refused after its first round leaves the edits undone from that file's
/// history to redo. While a copy plays, it does in the world as edited too.
///
/// The round makes an entity. The rest puts `b` under `a`, which another author put under `b`.
#[test]
fn a_save_refused_after_its_first_round_keeps_what_its_file_can_redo() {
    for plays in [false, true] {
        let dir = Scratch::new(&format!("scene-refused-round-{plays}"));
        let (mut file, ids) = project(&dir.0, 2);
        let mut cx = started(&dir.0);
        let mut stack = Stack::default();
        look_now(&mut cx, &mut stack);
        let main = dir.0.join("scenes").join("main.ron");
        let [a, b] = [0, 1].map(|at| file.entity(ids[at]).expect("alive"));
        file.get_mut::<Transform>(a).expect("placed").translation.x = 3.0;
        save(&main, &file.save_scene(&[a, b]).expect("saved"), 2);
        look_now(&mut cx, &mut stack);
        client(&mut cx, &mut stack, step("scenes/main.ron", true));
        assert_eq!(x(cx.world(), ids[0]), 0.0);
        if plays {
            stack.play(&mut cx, 0);
        }
        let under = Operation::Reparent {
            entity: ids[0],
            parent: Some(ids[1]),
        };
        apply(&mut cx, &mut stack, "agent", vec![under]);
        let made = file.spawn(Transform::IDENTITY);
        file.set_parent(b, Some(a)).expect("no cycle");
        save(&main, &file.save_scene(&[a, made]).expect("saved"), 4);
        look_now(&mut cx, &mut stack);
        let refused = cx.dev.reload.as_ref().expect("a refusal");
        assert_eq!(refused.error.as_deref(), Some("ecs.parent_cycle"));
        let made = file.id(made).expect("alive");
        assert!(cx.world().entity(made).is_none(), "rolled back");
        client(&mut cx, &mut stack, step("scenes/main.ron", false));
        assert!(stack.take_not_kept().is_none());
        assert_eq!(x(cx.world(), ids[0]), 3.0, "redone");
        if plays {
            stack.stop(&mut cx);
            assert_eq!(x(cx.world(), ids[0]), 3.0, "in the world as edited too");
            assert!(cx.world().entity(made).is_none(), "rolled back");
        }
    }
}
