use std::fs::{self, File};
use std::time::{Duration, SystemTime};

use gg_core::math::{DVec3, Vec3};

use super::*;
use crate::args::Net;
use crate::cells::CellState;
use crate::cells::tests::{id_of, look_at, scene as cells_scene, xs};
use crate::dirs::tests::Scratch;
use crate::ecs::Operation;
use crate::edits::Edit;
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

fn create() -> Operation {
    Operation::Create {
        entity: None,
        parent: None,
        components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
    }
}

fn set_x(id: EntityId, x: f32) -> Operation {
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
    let (_, ids) = project(&dir.0, 1);
    let id = ids[0];
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    stack.play(&mut cx, 0);
    fn edited(cx: &Context) -> &World {
        &cx.dev.edited.as_ref().expect("a copy plays").world
    }
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 2.0)]);
    assert_eq!((x(cx.world(), id), x(edited(&cx), id)), (2.0, 2.0));
    // As the copy's ticks might.
    let ticks = |operations| Edit::Apply {
        author: "ticks".to_owned(),
        operations,
    };
    cx.apply_edit(ticks(vec![set_x(id, 9.0)])).expect("set");
    assert_eq!(x(edited(&cx), id), 2.0, "the copy's alone");
    let made = apply(&mut cx, &mut stack, "gg", vec![create()]);
    let [made] = made[..] else {
        panic!("one made: {made:?}");
    };
    assert!(edited(&cx).entity(made).is_some(), "under the copy's ID");
    open_scene::save(&mut cx, None, false).expect("saved");
    let text = fs::read_to_string(dir.0.join("scenes/main.ron")).expect("read");
    let mut saved = World::seeded(3);
    saved.register::<Transform>().expect("registered");
    saved.load_scene(&text).expect("it loads");
    assert_eq!(
        x(&saved, id),
        2.0,
        "the world as edited, without the ticks'"
    );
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
    assert!(cx.world().entity(made).is_none() && edited(&cx).entity(made).is_none());
    client(&mut cx, &mut stack, redo());
    assert!(cx.world().entity(made).is_some() && edited(&cx).entity(made).is_some());
    let theirs = EntityId::new(0xc0de).expect("not zero");
    let create = Operation::Create {
        entity: Some(theirs),
        parent: None,
        components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
    };
    cx.apply_edit(ticks(vec![create])).expect("made");
    apply(&mut cx, &mut stack, "gg", vec![set_x(theirs, 5.0)]);
    assert!(edited(&cx).entity(theirs).is_none());
    client(&mut cx, &mut stack, undo());
    assert_eq!(x(cx.world(), theirs), 0.0, "undone in the copy");
    assert!(
        edited(&cx).entity(made).is_some(),
        "another edit, not undone there"
    );
    client(&mut cx, &mut stack, undo());
    assert!(cx.world().entity(made).is_none() && edited(&cx).entity(made).is_none());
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
    let text = fs::read_to_string(dir.0.join("scenes/main.ron")).expect("read");
    let mut saved = World::seeded(3);
    saved.register::<Transform>().expect("registered");
    saved.load_scene(&text).expect("it loads");
    assert_eq!(
        x(&saved, id),
        2.0,
        "the world as edited, without the copy's own"
    );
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

/// Once the copy's ticks change scene, no edit passes through.
///
/// Nor does an undo the copy refuses for the change (`ops.scene_changed`), which keeps its edit.
#[test]
fn a_copy_that_changed_scene_passes_no_edit_through() {
    let dir = Scratch::new("scene-files-through-changed");
    let (mut cx, mut stack, id) = playing(&dir);
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 2.0)]);
    // As the copy's ticks might for their next level. Here it's the same file again.
    let text = fs::read_to_string(dir.0.join("scenes/main.ron")).expect("read");
    let world = cx.world_mut();
    world
        .change_entities("scenes/main.ron", &text)
        .expect("changed");
    apply(&mut cx, &mut stack, "gg", vec![set_x(id, 5.0)]);
    assert_eq!((x(cx.world(), id), x(held(&cx), id)), (5.0, 2.0));
    let undo = || Edit::Undo {
        author: "gg".to_owned(),
        force: false,
    };
    client(&mut cx, &mut stack, undo());
    assert_eq!((x(cx.world(), id), x(held(&cx), id)), (0.0, 2.0));
    let code = refused(&mut cx, &mut stack, undo());
    assert_eq!(code, "ops.scene_changed");
    assert_eq!(x(held(&cx), id), 2.0, "not undone there");
}

/// A prefab saved while a copy plays holds its entities as the world as edited has them.
///
/// It doesn't hold them as the copy's ticks left them. Its link passes through to that world.
#[test]
fn a_prefab_saved_while_a_copy_plays_holds_the_world_as_edited() {
    let dir = Scratch::new("scene-files-through-prefab");
    let (mut cx, mut stack, id) = playing(&dir);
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
    for world in [cx.world(), held(&cx)] {
        let root = world.entity(id).expect("alive");
        assert!(world.get::<crate::PrefabRoot>(root).is_some(), "linked");
    }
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
    let mut loaded = World::seeded(5);
    loaded.register::<Transform>().expect("registered");
    loaded
        .load_scene(&crate::ecs::read_scene(&main).expect("read"))
        .expect("loaded");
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
    let mut loaded = World::seeded(5);
    loaded.register::<Transform>().expect("registered");
    loaded.load_scene(&text).expect("loaded");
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
    let resolve = |cx: &Context, path: &str| open_scene::resolve(cx, Path::new(path), false);
    let to = resolve(&cx, "scenes/other.ron").expect("in the scenes folder");
    let watched = open_scene::save(&mut cx, Some(to), false).expect_err("another's");
    assert_eq!(watched.code(), "scene.watched", "{watched}");
    let to = resolve(&cx, "scenes/copy.ron").expect("in the scenes folder");
    let revision = cx.dev.counts.edits;
    open_scene::save(&mut cx, Some(to), false).expect("saved as");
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
    // An untitled scene saves only to a path.
    open_scene::new(&mut cx, &mut stack).expect("emptied");
    let untitled = open_scene::save(&mut cx, None, false).expect_err("untitled");
    assert_eq!(untitled.code(), "scene.untitled", "{untitled}");
}

/// A lockstep host's save is sent: it writes only the open scene's file, keeping the text last
/// applied.
///
/// So the watch's next look applies the save like any other, as both peers do at a tick. Another
/// path is refused, because no peer watches it.
#[test]
fn a_sent_save_writes_the_file_alone_for_the_watch_to_apply() {
    let dir = Scratch::new("open-scene-save-sent");
    let (_, ids) = project(&dir.0, 1);
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    look_now(&mut cx, &mut stack);
    let applied = cx.scene.scenes.files[0].text.clone();
    // As the peers' ticks might.
    let ticks = Edit::Apply {
        author: "ticks".to_owned(),
        operations: vec![set_x(ids[0], 9.0)],
    };
    cx.apply_edit(ticks).expect("set");
    open_scene::save(&mut cx, None, true).expect("saved");
    let main = dir.0.join("scenes").join("main.ron");
    let text = crate::ecs::read_scene(&main).expect("read");
    assert_ne!(text.as_str(), &*applied);
    assert_eq!(cx.scene.scenes.files[0].text, applied, "kept nothing");
    look_now(&mut cx, &mut stack);
    assert_eq!(
        &*cx.scene.scenes.files[0].text, text,
        "applied by the watch"
    );
    assert_eq!(x(cx.world(), ids[0]), 9.0);
    let to = open_scene::resolve(&cx, Path::new("scenes/copy.ron"), false).expect("a path");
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
    let mut loaded = World::seeded(5);
    loaded.register::<Transform>().expect("registered");
    loaded.load_scene(&text).expect("loaded");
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
    // A create undone keeps its ID for the redo, until the next edit drops the redo.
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
    super::apply_save(&mut cx, edit, &author, text).expect("applied");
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
        let x = match cell {
            100 => 1005.0,
            cell => cell as f32 * 10.0 + 5.0,
        };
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
    assert_eq!(file_ids(&cell(0)), [0; 0], "emptied");
    assert_eq!(file_ids(&cell(1)), [one]);
    assert_eq!(file_ids(&cell(2)), [zero, two], "moved in");
    assert_eq!(file_ids(&scenes.join("main.ron")), [0xa0, OWN]);
    let text = crate::ecs::read_scene(&cell(1)).expect("read");
    assert!(
        text.contains("16.0") && !text.contains("Streamed"),
        "{text}"
    );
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
    open_scene::save(&mut cx, None, false).expect("saved");
    let mut held = vec![one, copy];
    held.sort_unstable();
    assert_eq!(file_ids(&cell(1)), held, "the duplicate in its cell's");
    assert_eq!(file_ids(&cell(2)), [zero]);
    assert_eq!(file_ids(&scenes.join("main.ron")), [two, 0xa0, OWN]);
    assert!(!open_scene::unsaved(&mut cx, 0));
    // Into cell 3, which has no file: it comes in, and the save makes its file. That file holds
    // what the cell does from then on.
    apply(&mut cx, &mut stack, "agent", vec![set_x(id_of(1), 35.0)]);
    cx.stream_stopped();
    cx.stream_stopped();
    assert_eq!(xs(cx.world()), [0, 1, 2, 3]);
    open_scene::save(&mut cx, None, false).expect("saved");
    assert_eq!(file_ids(&cell(3)), [one]);
    assert!(!open_scene::unsaved(&mut cx, 0), "its file's");
    open_scene::save(&mut cx, None, false).expect("saved again");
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
    assert_eq!(file_ids(&cell(4)), [0x104]);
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
    let at = |cx: &Context| {
        let world = cx.world();
        let four = world.entity(four).expect("in");
        world.get::<Transform>(four).expect("placed").translation.x
    };
    assert_eq!(at(&cx), 46.0, "as its file has it");

    // Into cell 80, made, which hasn't come in.
    apply(&mut cx, &mut stack, "agent", vec![set_x(id_of(0), 805.0)]);
    let refused = open_scene::save(&mut cx, None, false).expect_err("refused");
    assert_eq!(refused.code(), "scene.cell_out", "{refused:#}");
    assert!(!cell(80).exists());
    cx.stream_stopped();
    cx.stream_stopped();
    open_scene::save(&mut cx, None, false).expect("saved once it's in");
    assert_eq!(file_ids(&cell(80)), [id_of(0).get(), 0x150]);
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
    // One frame notes it coming, the next brings it in.
    cx.stream_stopped();
    cx.stream_stopped();
    assert_eq!(xs(cx.world()), [0, 1, 2, 100], "the root's cell came in");
    open_scene::save(&mut cx, None, false).expect("saved");
    let held = [id_of(0).get(), id_of(100).get()];
    assert_eq!(file_ids(&scenes.join("cells/100_0_0.ron")), held);
}

/// A world's save is refused, writing nothing, while its cells' folder reaches outside the asset
/// root.
///
/// The folder is world state, which a lockstep joiner's edit sets on its host too, or a mod. So a
/// save never writes cells' files where they would point.
#[test]
fn a_world_s_save_is_refused_while_its_cells_folder_reaches_outside_the_root() {
    let dir = Scratch::new("open-scene-world-outside");
    let scenes = world_project(&dir.0);
    // A folder beside the project's, which a save could write cells' files in.
    let beside = format!("gg-open-scene-world-outside-cells-{}", std::process::id());
    let outside = Scratch(dir.0.with_file_name(&beside));
    fs::create_dir_all(&outside.0).expect("a directory");
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("loaded");
    bring_cells_in(&mut cx);
    let main = crate::ecs::read_scene(&scenes.join("main.ron")).expect("read");
    let folder = Operation::Set {
        entity: EntityId::new(0xa0).expect("an ID"),
        component: "Cells".into(),
        path: "folder".to_owned(),
        value: Value::String(format!("../{beside}")),
    };
    let operations = vec![set_x(id_of(1), 16.0), folder];
    apply(&mut cx, &mut stack, "agent", operations);
    let refused = open_scene::save(&mut cx, None, false).map_err(|error| error.code().as_str());
    let written: Vec<_> = (fs::read_dir(&outside.0).expect("listed").flatten())
        .map(|entry| entry.file_name())
        .collect();
    assert!(written.is_empty(), "written outside the root: {written:?}");
    assert_eq!(refused, Err("scene.bad_path"));
    let now = crate::ecs::read_scene(&scenes.join("main.ron")).expect("read");
    assert_eq!(now, main, "nothing written");
}

/// A world's save writes no cell's file in a cells' folder outside the project's scenes folders.
///
/// Here the world names `src`, a folder of the project's, as a host's or a server's world may. The
/// save refuses each cell it would write there (`scene.bad_path`), writing nothing. The scene is
/// unsaved meanwhile, and lists those cells.
#[test]
fn a_world_s_save_writes_no_cell_outside_the_scenes_folders() {
    use crate::cells::Cell;
    use gg_core::math::IVec3;

    let dir = Scratch::new("open-scene-world-src");
    let scenes = world_project(&dir.0);
    let src = dir.0.join("src");
    fs::create_dir_all(&src).expect("a directory");
    let mut cx = started(&dir.0);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("loaded");
    bring_cells_in(&mut cx);
    let main = crate::ecs::read_scene(&scenes.join("main.ron")).expect("read");
    let folder = Operation::Set {
        entity: EntityId::new(0xa0).expect("an ID"),
        component: "Cells".into(),
        path: "folder".to_owned(),
        value: Value::String("src".to_owned()),
    };
    apply(
        &mut cx,
        &mut stack,
        "agent",
        vec![set_x(id_of(1), 16.0), folder],
    );
    let refused = open_scene::save(&mut cx, None, false).map_err(|error| error.code().as_str());
    let written: Vec<_> = (fs::read_dir(&src).expect("listed").flatten())
        .map(|entry| entry.file_name())
        .collect();
    assert!(
        written.is_empty(),
        "written outside the scenes folders: {written:?}"
    );
    assert_eq!(refused, Err("scene.bad_path"));
    let now = crate::ecs::read_scene(&scenes.join("main.ron")).expect("read");
    assert_eq!(now, main, "nothing written");
    assert!(open_scene::unsaved(&mut cx, 0));
    let cells = [0, 1, 2].map(|x| Cell(IVec3::new(x, 0, 0)));
    assert_eq!(open_scene::unsaved_cells(&mut cx, 0), cells);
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
/// It applies as an edit of its own, which an undo takes back, and a root it adds streams. A cell
/// file made since brings its cell in. A cell file saved while a copy plays applies to the world as
/// edited too.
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
