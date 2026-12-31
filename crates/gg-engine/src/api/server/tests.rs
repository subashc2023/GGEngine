use std::cell::Cell;
use std::io::{self, BufReader, Read as _, Write as _};
use std::net::TcpStream;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Instant, SystemTime};

use gg_api::asset::AssetKind;
use gg_api::{
    Applied, AssetList, Captured, Client, EntityList, Fitted, Framed, Heard, ListedOrphan,
    LogEvents, Picked, Pulse, Refined, Request, SavedPrefab, Session, Side, Snapshotted,
};
use gg_core::math::{DVec3, Mat4, Vec3, Vec4};
use gg_renderer::{Streaming, Viewpoint};
use serde_json::{Value, json};
use subsecond::JumpTable;
use tracing::Level;

use super::*;

use super::connection::{
    Answer, HELLO_TIMEOUT, InFlight, Keyed, MOST_SAYING_HELLO, OWN, granted, method_needs, needs,
    note, read_hello,
};
use super::files::{engine_named, prune};
use super::parse::{Among, CastAlong, METHODS, MOST_STEPS, parse};
use super::view::{CAPTURE_WAIT, COMPILE_WAIT, TRACE_WAIT};
use super::world::{Subject, listed};
use crate::api::Waiting;
use crate::args::Net;
use crate::codes;
use crate::dirs::tests::Scratch;
use crate::grant::Grant;
use crate::grid::Plane;
use crate::net::Lockstep;
use crate::recording::Recorder;
use crate::render_thread::{Extracted, LAMPS_WAIT, Shot};
use crate::scene_files::tests as scenes;
use crate::{
    BoxCollider2D, EntityId, Event, Key, MouseButton, Name, PrefabRoot, Sprite, Tick, Transform,
    Viewport,
};

/// Pruning keeps only the newest engine-named files. Client-named files, other kinds and
/// directories stay.
#[test]
fn the_newest_captures_alone_are_kept() {
    let dir = std::env::temp_dir().join(format!("gg-prune-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("gg")).expect("a directory");
    let epoch = std::time::SystemTime::UNIX_EPOCH;
    let files = [
        ("sandbox-7-1.png", 1),
        ("sandbox-7-2.png", 4),
        ("sandbox-9-1.png", 2),
        ("sandbox-9-2.png", 3),
        ("view.png", 0),
        ("my-shot-1.png", 0),
    ];
    for (name, secs) in files {
        let file = fs::File::create(dir.join(name)).expect("written");
        file.set_modified(epoch + Duration::from_secs(secs))
            .expect("its time set");
    }
    fs::write(dir.join("notes.txt"), "kept").expect("written");
    prune(&dir, "png", 2);
    let mut left: Vec<String> = (fs::read_dir(&dir).expect("listed").flatten())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(
        left,
        [
            "gg",
            "my-shot-1.png",
            "notes.txt",
            "sandbox-7-2.png",
            "sandbox-9-2.png",
            "view.png"
        ]
    );
    assert!(engine_named("shards-42-3.snapshot", "snapshot"));
    for name in [
        "shards-42.snapshot",
        "a-1-2.png",
        "-1-2.snapshot",
        "x-1-.snapshot",
    ] {
        assert!(!engine_named(name, "snapshot"), "{name}");
    }
}

/// How long a test waits before failing instead of hanging.
///
/// It bounds a hang, not work: a debug build's `fit_sound` and `refine_sound` take seconds on an
/// idle machine, and several times that on a loaded one.
const DEADLINE: Duration = Duration::from_secs(60);

/// Manifest of the project [`started`]'s game belongs to.
const PROJECT: &str = "games/tested/project.ron";

/// Starts the API for app `app`, for a game of [`PROJECT`] keeping no events.
///
/// `app` is unique per test, so concurrent tests write their own session files.
fn started(app: &str) -> (Api, Session) {
    started_keeping(app, Box::leak(Box::default()))
}

/// Like [`started`], but keeps the run's events in `events`.
///
/// The run's readings of the machine are [`readings`].
fn started_keeping(app: &str, events: &'static Events) -> (Api, Session) {
    let project = Some(Path::new(PROJECT));
    let system = Some(crate::system::Shared::of(&readings()));
    let api = Api::start(app, (false, None), None, events, None, project, system);
    let api = api.expect("the API starts");
    let pid = std::process::id();
    let file = crate::beside_exe("sessions").join(Session::file_name(app, pid));
    let text = fs::read(file).expect("the session file");
    (api, serde_json::from_slice(&text).expect("a session"))
}

/// Where request `id`'s answer goes.
///
/// It goes to `to`, which the test reads, with an in-flight place of its own.
fn reply(id: u64, to: &Sender<Answer>) -> Reply {
    Reply {
        id,
        to: to.clone(),
        flight: Arc::new(InFlight::default()).take(),
        keyed: None,
    }
}

/// A connection to `session`'s API, past hello, as raw lines.
fn said_hello(session: &Session) -> (TcpStream, BufReader<TcpStream>) {
    let (stream, mut reader, ours, challenge) = challenged(session, json!({}));
    let proof = gg_api::proof(&session.token, Side::Client, &ours, &challenge.nonce);
    let welcome = said(&stream, &mut reader, "prove", json!({ "proof": proof }));
    assert_eq!((welcome.id, welcome.error), (1, None));
    (stream, reader)
}

/// A connection to `session`'s API that said `hello` with a nonce and `params`' other fields, the
/// nonce, and the game's challenge.
fn challenged(
    session: &Session,
    mut params: Value,
) -> (TcpStream, BufReader<TcpStream>, String, gg_api::Challenge) {
    let stream = TcpStream::connect(session.address).expect("it connects");
    stream.set_read_timeout(Some(DEADLINE)).expect("a timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
    let ours = gg_api::nonce().expect("a nonce");
    params["nonce"] = json!(ours);
    let answer = said(&stream, &mut reader, "hello", params);
    let challenge = answer.result.expect("a challenge");
    let challenge = serde_json::from_str(challenge.get()).expect("a challenge");
    (stream, reader, ours, challenge)
}

/// The answer to `method` with `params`, said on `stream` with the ID 0 for `hello` and 1 for
/// any other.
fn said(
    stream: &TcpStream,
    reader: &mut BufReader<TcpStream>,
    method: &str,
    params: Value,
) -> gg_api::Answer {
    let id = u64::from(method != "hello");
    let request = json!({"id": id, "method": method, "params": params});
    let mut writer = stream;
    writer
        .write_all(format!("{request}\n").as_bytes())
        .expect("written");
    let answer = gg_api::read_line(reader).expect("an answer");
    serde_json::from_str(&answer.expect("a line")).expect("JSON")
}

/// Runs `client` against `session`'s API on its own thread, then returns `client`'s result.
///
/// Meanwhile this thread serves `api` as frames would, a tick each. Like a run's, the first frame
/// answers nothing, so a request finds what `frame` makes, such as drawn UIs.
fn serving<T: Send + 'static>(
    api: &mut Api,
    cx: &mut Context,
    stack: &mut Stack,
    stepper: &mut Stepper,
    session: Session,
    client: impl FnOnce(Client) -> T + Send + 'static,
    mut frame: impl FnMut(&mut Api, &mut Context, &Stepper),
) -> T {
    let client = thread::spawn(move || {
        client(Client::connect(&session, "test", DEADLINE).expect("it connects"))
    });
    let start = Instant::now();
    while !client.is_finished() {
        assert!(start.elapsed() < DEADLINE, "the client never finished");
        cx.take_reloaded(stack.records());
        crate::scene_files::sync_watch(cx, stack);
        if api.framed() {
            api.serve(cx, stack, stepper);
        } else {
            api.serve_first(cx);
        }
        stepper.step(Tick::DT, |_| true, || Duration::ZERO);
        frame(api, cx, stepper);
        thread::sleep(Duration::from_millis(1));
    }
    client.join().expect("the client didn't panic")
}

/// What [`a_client_pauses_and_steps_the_simulation_and_reads_the_world`]'s client gets.
struct Read {
    paused: Status,
    stepped: Status,
    status: Status,
    page: EntityList,
    rest: EntityList,
    all: EntityList,
    fielded: EntityList,
    entity: Value,
    kid: Value,
    sprite: Value,
    field: f32,
    types: gg_api::Types,
    hash: Hash,
    refused: Vec<String>,
}

/// A client pauses, steps and reads the world: status, entity pages, an entity, a field, types
/// (described by themselves) and the hash. Wrong requests get a code.
#[test]
fn a_client_pauses_and_steps_the_simulation_and_reads_the_world() {
    let (mut api, session) = started("Api Reads");
    let mut cx = Context::seeded(1);
    let world = cx.world_mut();
    let at = Transform {
        translation: DVec3::new(1.0, 2.0, 3.0),
        ..Transform::IDENTITY
    };
    let hero = world.spawn((at, Name("Hero".to_owned())));
    let kid = world.spawn(Transform::IDENTITY);
    world.set_parent(kid, Some(hero)).expect("alive");
    let sprites = [(); 3].map(|()| world.spawn((at, Sprite::default())));
    let [hero, kid, sprite] =
        [hero, kid, sprites[0]].map(|entity| world.id(entity).expect("alive").to_string());
    let mut stepper = Stepper::default();
    let asked = [hero.clone(), kid.clone(), sprite];
    let client = move |mut client: Client| {
        let [hero, kid, sprite] = asked;
        let field = json!({"id": hero, "component": "Transform", "path": "translation.y"});
        let refused = [
            ("entity", json!({"id": "0000000000000001"})),
            ("get", json!({"id": hero, "component": "Nope"})),
            ("step", json!({"ticks": 0})),
            ("bogus", Value::Null),
            ("entities", json!({"fields": ["Nope.x"]})),
            ("entities", json!({"fields": ["Transform.nope"]})),
        ];
        let fields = json!({"fields": ["Transform.translation.y", "Name"]});
        Read {
            paused: client.call_as("pause", ()).expect("pauses"),
            stepped: client.call_as("step", json!({"ticks": 3})).expect("steps"),
            status: client.call_as("status", ()).expect("a status"),
            page: (client.call_as("entities", json!({"with": "Sprite", "take": 2})))
                .expect("a page"),
            rest: client
                .call_as("entities", json!({"skip": 4}))
                .expect("the rest"),
            all: client.call_as("entities", ()).expect("them all"),
            fielded: client.call_as("entities", fields).expect("fields"),
            entity: client
                .call_as("entity", json!({"id": hero}))
                .expect("the hero"),
            kid: client
                .call_as("entity", json!({"id": kid}))
                .expect("the kid"),
            sprite: client
                .call_as("entity", json!({"id": sprite}))
                .expect("a sprite"),
            field: client.call_as("get", field).expect("its y"),
            types: client.call_as("types", ()).expect("the types"),
            hash: client.call_as("hash", ()).expect("a hash"),
            refused: (refused.into_iter())
                .map(|(method, params)| client.call(method, params).expect_err(method).code)
                .collect(),
        }
    };
    let read = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert!(read.paused.paused);
    assert_eq!(
        read.stepped.ticks,
        read.paused.ticks + 3,
        "answered once its ticks ran"
    );
    assert_eq!(
        (read.status.ticks, read.status.paused),
        (read.stepped.ticks, true)
    );
    assert_eq!(read.status.entities, 5);
    assert_eq!((read.page.total, read.page.entities.len()), (3, 2));
    assert!(
        read.page.entities[0]
            .components
            .contains(&"Sprite".to_owned())
    );
    assert_eq!((read.rest.total, read.rest.entities.len()), (5, 1));
    let listed = |id: &str| read.all.entities.iter().find(|listed| listed.id == id);
    let listed = |id: &str| listed(id).expect("listed");
    assert_eq!(listed(&hero).children, std::slice::from_ref(&kid));
    assert_eq!(listed(&kid).parent.as_ref(), Some(&hero));
    assert!(
        read.all
            .entities
            .iter()
            .all(|listed| listed.fields.is_empty())
    );
    // A field of a component an entity lacks is left out.
    let fielded = |id: &str| read.fielded.entities.iter().find(|listed| listed.id == id);
    let fields = |id: &str| &fielded(id).expect("listed").fields;
    let hero_y = fields(&hero).get("Transform.translation.y");
    assert_eq!(hero_y, Some(&json!(2.0)));
    assert!(fields(&hero).contains_key("Name"));
    let kid_fields: Vec<&String> = fields(&kid).keys().collect();
    assert_eq!(kid_fields, ["Transform.translation.y"]);
    assert_eq!(read.entity["name"], "Hero");
    assert_eq!(read.entity["parent"], Value::Null);
    assert_eq!(read.entity["children"], json!([kid]));
    let translation = &read.entity["components"]["Transform"]["translation"];
    assert_eq!(*translation, json!([1.0, 2.0, 3.0]));
    // The root's space is world space; the kid's is the hero's space.
    let space = |translation: [f32; 3]| {
        let matrix = Mat4::from_translation(Vec3::from_array(translation));
        json!({"matrix": matrix.to_cols_array(), "rotation": [0.0, 0.0, 0.0, 1.0]})
    };
    assert_eq!(read.entity["space"], space([0.0; 3]));
    assert_eq!(read.kid["space"], space([1.0, 2.0, 3.0]));
    assert_eq!(read.field, 2.0);
    // `bounds` (world space) appears only where something draws, here or below.
    let bounds = &read.sprite["bounds"];
    assert_eq!(bounds["center"], json!([1.0, 2.0, 3.0]));
    let radius = bounds["radius"].as_f64().expect("a radius") as f32;
    assert_eq!(radius, std::f32::consts::FRAC_1_SQRT_2);
    assert!(read.entity.get("bounds").is_none() && read.kid.get("bounds").is_none());
    let types = cx.world().types();
    let names: Vec<&str> = read
        .types
        .components
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, cx.world().component_types().collect::<Vec<_>>());
    let parent = read.types.components.iter().find(|c| c.name == "Parent");
    let refused = parent.expect("a parent's type").refused.as_ref();
    assert!(
        refused.is_some_and(|refused| refused.message.contains("entity")),
        "{refused:?}"
    );
    let described = json::described(&read.types).expect("described");
    assert_eq!(described.types.iter().len(), types.iter().len());
    for ((_, ours), (_, theirs)) in types.iter().zip(described.types.iter()) {
        assert_eq!(ours, theirs, "described as it is");
    }
    let transform = described
        .components
        .iter()
        .find(|(name, _)| name == "Transform");
    let transform = transform.map(|(_, default)| default.as_ref().ok());
    let identity = crate::Reflect::to_value(&Transform::IDENTITY);
    assert_eq!(transform, Some(Some(&identity)));
    assert_eq!(
        read.hash.content,
        format!("{:016x}", cx.world().hash().content)
    );
    let codes = [
        "ecs.no_entity",
        "reflect.unknown_type",
        "api.bad_params",
        "api.unknown_method",
        "reflect.unknown_type",
        "reflect.no_field",
    ];
    assert_eq!(read.refused, codes);
}

/// `entities` lists only roots, or a parent's children in order, or those whose name holds a
/// text in any case, beside `with`.
#[test]
fn entities_are_listed_among_roots_children_and_names() {
    let mut world = crate::World::default();
    let named = |name: &str| (Transform::IDENTITY, Name(name.to_owned()));
    let level = world.spawn(named("Level"));
    let walls = ["North Wall", "Door", "south wall"].map(|name| world.spawn(named(name)));
    for wall in walls {
        world.set_parent(wall, Some(level)).expect("alive");
    }
    let lamp = world.spawn((
        Transform::IDENTITY,
        Sprite::default(),
        Name("Lamp".to_owned()),
    ));
    let id = |entity| world.id(entity).expect("alive").to_string();
    let listed = |from: &Among, name: Option<&str>, with: Option<&str>| {
        let which = Which { with, from, name };
        let page = list(&world, &which, 0, 100, &[]).map_err(|failure| failure.code)?;
        let page: EntityList = serde_json::from_str(&page).expect("a page");
        let ids: Vec<String> = page.entities.into_iter().map(|listed| listed.id).collect();
        assert_eq!(page.total, ids.len());
        Ok::<_, String>(ids)
    };
    assert_eq!(
        listed(&Among::Roots, None, None),
        Ok(vec![id(level), id(lamp)])
    );
    assert_eq!(
        listed(&Among::Roots, None, Some("Sprite")),
        Ok(vec![id(lamp)])
    );
    let children = Among::Children(Subject::Name("Level".to_owned()));
    assert_eq!(listed(&children, None, None), Ok(walls.map(id).to_vec()));
    let walled = Ok(vec![id(walls[0]), id(walls[2])]);
    assert_eq!(listed(&children, Some("wall"), None), walled);
    assert_eq!(listed(&Among::All, Some("wall"), None), walled);
    assert_eq!(listed(&Among::All, None, None).map(|ids| ids.len()), Ok(5));
    let nobody = Among::Children(Subject::Name("Nobody".to_owned()));
    assert_eq!(listed(&nobody, None, None), Err("ecs.no_entity".to_owned()));
    assert_eq!(
        listed(&Among::Roots, None, Some("Nope")),
        Err("reflect.unknown_type".to_owned())
    );
}

/// `EntitiesCache` advances its revision only on structural, hierarchy, name, model-node, or type
/// changes; ignores `Transform` edits; short-circuits matching `since` polls with `unchanged: true`;
/// and caches unfiltered full-world JSON.
#[test]
fn entities_cache_only_reserializes_when_list_state_changes() {
    let mut world = crate::World::default();
    let parent_a = world.spawn((Transform::IDENTITY, Name("Parent A".to_owned())));
    let parent_b = world.spawn((Transform::IDENTITY, Name("Parent B".to_owned())));
    let child = world.spawn((Transform::IDENTITY, Name("Child \"1\"".to_owned())));
    world.set_parent(child, Some(parent_a)).expect("alive");

    let all = Which {
        with: None,
        from: &Among::All,
        name: None,
    };
    let mut cache = EntitiesCache::default();
    let fetch =
        |cache: &mut EntitiesCache, world: &crate::World, since: Option<u64>| -> EntityList {
            let json = cache
                .list(world, &all, 0, 100, &[], since, None)
                .expect("entities listed");
            serde_json::from_str(&json).expect("valid EntityList JSON")
        };

    let first = fetch(&mut cache, &world, None);
    assert!(first.revision > 0);
    assert!(!first.unchanged);
    assert_eq!(first.total, 3);
    assert_eq!(first.entities.len(), 3);
    assert!(
        first
            .entities
            .iter()
            .any(|e| e.name.as_deref() == Some("Child \"1\""))
    );

    // Unchanged poll with matching `since` returns empty `entities` with `unchanged: true`.
    let clean = fetch(&mut cache, &world, Some(first.revision));
    assert_eq!(clean.revision, first.revision);
    assert!(clean.unchanged);
    assert_eq!(clean.total, 3);
    assert!(clean.entities.is_empty());

    // Mutating `Transform` (not in `Listed`) does not dirty the list or bump `revision`.
    world
        .get_mut::<Transform>(child)
        .expect("has transform")
        .translation
        .x += 5.0;
    let moved = fetch(&mut cache, &world, Some(first.revision));
    assert_eq!(moved.revision, first.revision);
    assert!(moved.unchanged);
    assert!(moved.entities.is_empty());

    // In-place `Name` edit dirties the list and returns the updated name.
    world.get_mut::<Name>(child).expect("has name").0 = "Renamed".to_owned();
    let renamed = fetch(&mut cache, &world, Some(first.revision));
    assert!(renamed.revision > first.revision);
    assert!(!renamed.unchanged);
    assert!(
        renamed
            .entities
            .iter()
            .any(|e| e.name.as_deref() == Some("Renamed"))
    );

    // In-place reparenting (`Parent` changes without a table move) dirties the list.
    world.set_parent(child, Some(parent_b)).expect("alive");
    let reparented = fetch(&mut cache, &world, Some(renamed.revision));
    assert!(reparented.revision > renamed.revision);
    assert!(!reparented.unchanged);
    let child_id = world.id(child).expect("alive").to_string();
    let parent_b_id = world.id(parent_b).expect("alive").to_string();
    let listed_child = reparented
        .entities
        .iter()
        .find(|e| e.id == child_id)
        .expect("child listed");
    assert_eq!(listed_child.parent.as_deref(), Some(parent_b_id.as_str()));

    // Spawning a new entity dirties the list.
    let extra = world.spawn((Transform::IDENTITY,));
    let spawned = fetch(&mut cache, &world, Some(reparented.revision));
    assert!(spawned.revision > reparented.revision);
    assert!(!spawned.unchanged);
    assert_eq!(spawned.total, 4);

    // Despawning dirties the list.
    world.despawn(extra).expect("alive");
    let despawned = fetch(&mut cache, &world, Some(spawned.revision));
    assert!(despawned.revision > spawned.revision);
    assert!(!despawned.unchanged);
    assert_eq!(despawned.total, 3);
}

/// `types` with names describes only those components, and the named types they hold through
/// their fields; without docs, it leaves every doc out.
#[test]
fn types_are_narrowed_to_those_named_and_what_they_hold() {
    let cx = Context::seeded(1);
    let world = cx.world();
    let all = json::describe(world, &gg_api::Describe::default()).expect("described");
    let info = |types: &gg_api::Types, name: &str| {
        let found = types.types.iter().find(|info| info.name == name);
        found.cloned()
    };
    // A component whose own type holds another named type, as a field's.
    let held = |info: &gg_api::TypeInfo| match &info.shape {
        gg_api::Shape::Struct { fields, .. } => fields.iter().find_map(|field| match &field.ty {
            gg_api::Type::Named(name) if *name != info.name => Some(name.clone()),
            _ => None,
        }),
        _ => None,
    };
    let (component, holds) = (all.components.iter())
        .find_map(|component| {
            let holds = held(&info(&all, &component.name)?)?;
            Some((component.name.clone(), holds))
        })
        .expect("a component holding a named type");
    let asked = gg_api::Describe {
        names: vec![component.clone()],
        docs: false,
    };
    let some = json::describe(world, &asked).expect("described");
    let names: Vec<&str> = some.components.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, [component.as_str()]);
    assert!(info(&some, &component).is_some(), "{component}'s own type");
    assert!(info(&some, &holds).is_some(), "{component} holds {holds}");
    assert!(some.types.len() < all.types.len());
    assert_eq!(some.revision, all.revision);
    let no_docs = |info: &gg_api::TypeInfo| {
        let fields: Vec<&gg_api::FieldInfo> = match &info.shape {
            gg_api::Shape::Struct { fields, .. } => fields.iter().collect(),
            gg_api::Shape::Enum(variants) => variants.iter().flat_map(|v| &v.fields).collect(),
            gg_api::Shape::Opaque => Vec::new(),
        };
        info.doc.is_empty() && fields.iter().all(|field| field.doc.is_empty())
    };
    assert!(some.types.iter().all(no_docs));
    assert!(!all.types.iter().all(no_docs), "docs by default");
    let unknown = gg_api::Describe {
        names: vec!["Nope".to_owned()],
        docs: true,
    };
    let refused = json::describe(world, &unknown)
        .err()
        .map(|error| error.code().to_string());
    assert_eq!(refused.as_deref(), Some("reflect.unknown_type"));
}

#[test]
fn an_edit_can_refer_to_an_earlier_create_even_on_replay() {
    use crate::reflect::text::{self, Text};

    #[derive(Clone, crate::Reflect)]
    enum Destination {
        Follow(Option<crate::Entity>),
    }

    #[derive(Clone, crate::Component)]
    struct Route {
        destinations: Vec<Destination>,
    }

    let mut cx = Context::seeded(1);
    cx.world_mut().register::<Route>().expect("registered");
    let target = EntityId::new(1).expect("nonzero");
    let requests = json!([
        {"create": {"id": target.to_string(), "components": {}}},
        {"create": {"components": {"Route": {"destinations": [{"Follow": target.to_string()}]}}}}
    ]);
    let edit = Edit::Apply {
        author: "gg".into(),
        operations: operations(
            cx.world(),
            serde_json::from_value(requests).expect("requests"),
        )
        .expect("operations"),
    };
    let mut line = String::new();
    text::write(&mut line, &edit.to_value(), cx.world());
    let read = Text::parse(&line, 1).expect("recorded edit");
    let replay = Edit::from_value(&read.edit_value(cx.world())).expect("read edit");
    assert_eq!(edit, replay);
    cx.apply_edit(replay).expect("applied");
    let world = cx.world();
    let route = world.query::<&Route>().next().expect("route");
    let [Destination::Follow(Some(entity))] = route.destinations[..] else {
        panic!("one target");
    };
    assert_eq!(world.id(entity), Some(target));
}

/// A reparent in place keeps its entity's place as the edit's earlier operations leave it, under a
/// parent they make too. While a copy plays, it does so in each world by that world's own places.
#[test]
fn a_reparent_in_place_keeps_its_entitys_place_in_each_world() {
    let mut cx = Context::seeded(1);
    let mut stack = Stack::default();
    let at = |x: f64| crate::Transform {
        translation: gg_core::math::DVec3::new(x, 0.0, 0.0),
        ..crate::Transform::IDENTITY
    };
    let [enemy, _, crate_] = [("Enemy", 0.0), ("Group", 10.0), ("Crate", 1.0)]
        .map(|(name, x)| cx.world_mut().spawn((crate::Name(name.to_owned()), at(x))));
    stack.play(&mut cx, 0);
    // As the copy's ticks might.
    cx.world_mut().insert(enemy, at(50.0)).expect("alive");
    let places = |cx: &Context, entity| {
        let edited = &cx.dev.edited.as_ref().expect("a copy plays").world;
        [cx.world(), edited].map(|world| {
            let global = world.global_transform(entity).expect("alive");
            global.matrix.translation.x
        })
    };
    let mut offer = |cx: &mut Context, edit| {
        let crate::layer::Offered::Now(done) = stack.offer(cx, edit, false) else {
            panic!("applied now, outside a lockstep session");
        };
        done.expect("applied");
        assert!(stack.take_not_kept().is_none());
    };
    let mut apply = |cx: &mut Context, asked: Value| {
        let asked = serde_json::from_value(asked).expect("requests");
        let edit = Edit::Apply {
            author: "gg".to_owned(),
            operations: operations(cx.world(), asked).expect("operations"),
        };
        offer(cx, edit);
    };
    let under = |id: &str, parent: &str| json!({"reparent": {"id": id, "parent": parent, "in_place": true}});
    apply(&mut cx, json!([under("Enemy", "Group")]));
    assert_eq!(places(&cx, enemy), [50.0, 0.0]);

    let made = "00000000000000aa";
    let made =
        json!({"create": {"id": made, "components": {"Transform": {"translation": [5, 0, 0]}}}});
    apply(&mut cx, json!([made, under("Crate", "00000000000000aa")]));
    assert_eq!(places(&cx, crate_), [1.0, 1.0]);
    let set = json!({"set": {"id": "Crate", "component": "Transform", "path": "translation.x",
        "value": 9}});
    apply(&mut cx, json!([set, under("Crate", "Group")]));
    assert_eq!(places(&cx, crate_), [14.0, 14.0]);
    for expected in [[1.0, 1.0], [1.0, 1.0]] {
        let undo = Edit::Undo {
            author: "gg".to_owned(),
            force: false,
        };
        offer(&mut cx, undo);
        assert_eq!(places(&cx, crate_), expected);
    }
}

/// The tool API's errors list every name an agent picks from, each by its first 64 bytes, past the
/// 2 KiB of names an error a script gets lists: a world's types where a request names one that
/// isn't there, a type's fields where a path or a value does, and an enum's variants. So do
/// edits, `get` and `entities`.
///
/// Where they listed names as a script's errors do, they ended `and 70 more` and `and 68 more`.
#[test]
fn the_tool_api_s_errors_list_every_name() {
    use std::borrow::Cow;

    use crate::ecs::Kind;
    use crate::reflect::{Ident, Shape, Type, Types, Value as Reflected, Variant};

    let mut world = crate::World::default();
    let named = |i: usize| format!("T{i:059}");
    let long = format!("L{}", "x".repeat(1 << 10));
    let fields: Vec<_> = (0..100)
        .map(|i| (Ident::Owned(named(i)), Kind::Number, Reflected::F64(0.0)))
        .collect();
    for name in (0..100).map(named).chain([long.clone()]) {
        world
            .declare(&name, "A test's.", fields.clone())
            .expect("declared");
    }
    let wide = named(0);
    let held = world.spawn(());
    world.add_default(held, &wide).expect("added");
    let id = world.id(held).expect("alive");
    let (last, shown) = (named(99), &long[..64]);
    // The last name is a type's, a field's and a variant's.
    let lists_every = |refused: Failure, code: &str| {
        let message = &refused.message;
        assert_eq!(refused.code, code, "{message}");
        assert!(message.contains(&format!("`{last}`")), "{message}");
        assert!(!message.contains(" more") && !message.contains(&long[..65]));
        if code == "reflect.unknown_type" {
            assert!(message.contains(&format!("`{shown}`")), "{message}");
        }
    };
    let (unknown, no_field, at) = ("reflect.unknown_type", "reflect.no_field", id.to_string());
    let edits = [
        (json!({"create": {"components": {"Nope": {}}}}), unknown),
        (json!({"add": {"id": at, "component": "Nope"}}), unknown),
        (json!({"remove": {"id": at, "component": "Nope"}}), unknown),
        (
            json!({"set": {"id": at, "component": wide, "path": "nope", "value": 1}}),
            no_field,
        ),
        (
            json!({"revert": {"id": at, "component": wide, "path": "nope"}}),
            no_field,
        ),
    ];
    for (edit, code) in edits {
        let edit: gg_api::Operation = serde_json::from_value(edit).expect("an operation");
        let refused = operations(&world, vec![edit]).expect_err(code);
        lists_every(refused, code);
    }
    lists_every(field(&world, id, "Nope", "").expect_err(unknown), unknown);
    let got = field(&world, id, &wide, "nope").expect_err(no_field);
    let says = format!("can't get `{wide}.nope` of entity {id}: ");
    assert!(got.message.starts_with(&says), "{}", got.message);
    lists_every(got, no_field);
    let all = Among::All;
    let which = Which {
        with: Some("Nope"),
        from: &all,
        name: None,
    };
    lists_every(
        list(&world, &which, 0, 10, &[]).expect_err(unknown),
        unknown,
    );
    let which = Which {
        with: None,
        ..which
    };
    let nope = [(wide.clone(), "nope".to_owned())];
    lists_every(
        list(&world, &which, 0, 10, &nope).expect_err(no_field),
        no_field,
    );
    let ty = Type::Named(world.types().find(&wide).expect("declared"));
    let error = json::read(&json!({"nope": 1}), &ty, &world).expect_err(no_field);
    lists_every(failure(&error), no_field);
    // A Rust enum of as many variants.
    struct Choice;
    let variants = (0..100).map(|i| Variant {
        name: Ident::Owned(named(i)),
        fields: Vec::new(),
        tuple: false,
    });
    let mut types = Types::default();
    let choice = types.add::<Choice>(Cow::Borrowed("Choice"), Cow::Borrowed(""), |_| {
        Ok(Shape::Enum(variants.collect()))
    });
    let choice = choice.expect("described");
    let error = json::read(&json!("Nope"), &choice, &json::Remote(&types));
    let no_variant = "reflect.no_variant";
    lists_every(failure(&error.expect_err(no_variant)), no_variant);
}

/// `edits` with `last` answers each list's last edits, those undo and redo step first, and counts
/// the rest.
#[test]
fn edits_answer_the_last_of_each_list_and_count_the_rest() {
    let (mut api, session) = started("Api Edits Last");
    let mut cx = Context::seeded(3);
    let hero = cx.world_mut().spawn(Transform::IDENTITY);
    let hero_id = cx.world().id(hero).expect("alive").to_string();
    let mut stepper = Stepper::default();
    stepper.pause();
    let client = move |mut client: Client| {
        for x in [1, 2, 3, 4] {
            let set = json!({"id": hero_id, "component": "Transform", "path": "translation.x", "value": x});
            let apply = json!({"operations": [{"set": set}]});
            client.call_as::<Applied>("apply", apply).expect("set");
        }
        for _ in 0..2 {
            client
                .call_as::<Option<gg_api::Edit>>("undo", ())
                .expect("undone");
        }
        let last: History = client
            .call_as("edits", json!({"last": 1}))
            .expect("the edits");
        let all: History = client.call_as("edits", ()).expect("the edits");
        (last, all)
    };
    let (last, all) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    let [last] = &last.authors[..] else {
        panic!("one author: {last:?}");
    };
    let [all] = &all.authors[..] else {
        panic!("one author: {all:?}");
    };
    assert_eq!((all.done.len(), all.undone.len()), (2, 2));
    assert_eq!((all.done_more, all.undone_more), (0, 0));
    assert_eq!(
        (&last.done[..], &last.undone[..]),
        (&all.done[1..], &all.undone[1..])
    );
    assert_eq!((last.done_more, last.undone_more), (1, 1));
}

/// A capture's view scales down to its most side, each pixel the mean of those it covers, and
/// keeps its shape.
#[test]
fn a_scaled_capture_keeps_its_shape_and_means_its_pixels() {
    // 4x2: a white column, a black one, then two gray.
    let row = [
        [255u8; 4],
        [0, 0, 0, 255],
        [100, 100, 100, 255],
        [100, 100, 100, 255],
    ];
    let pixels: Vec<u8> = [row, row].iter().flatten().flatten().copied().collect();
    let shot = Arc::new(Shot {
        size: [4, 2],
        pixels,
    });
    let half = view::scaled(&shot, 2);
    assert_eq!(half.size, [2, 1]);
    let means = [128, 128, 128, 255, 100, 100, 100, 255];
    assert_eq!(half.pixels, means);
    assert!(
        Arc::ptr_eq(&view::scaled(&shot, 4), &shot),
        "a shot that fits is as it is"
    );
    // A side never shrinks past a pixel.
    let thin = view::scaled(&shot, 1);
    assert_eq!(thin.size, [1, 1]);
    // A rect keeps its part; one outside the shot keeps nothing.
    let cropped = view::crop(&shot, Some([1, 0, 2, 9])).expect("overlaps");
    assert_eq!(cropped.size, [2, 2]);
    assert!(view::crop(&shot, Some([4, 0, 1, 1])).is_none());
}

/// A request that takes an entity's ID also takes the name of the one entity with that name.
#[test]
fn an_entity_is_named_by_its_id_or_by_the_one_entity_with_its_name() {
    let (mut api, session) = started("Api Names");
    let mut cx = Context::seeded(1);
    let world = cx.world_mut();
    let hero = world.spawn((Transform::IDENTITY, Name("Hero".to_owned())));
    let twins = [(); 2].map(|()| world.spawn(Name("Twin".to_owned())));
    let id = |entity| world.id(entity).expect("alive").to_string();
    let hero = id(hero);
    let twins = twins.map(id);
    let mut stepper = Stepper::default();
    // Compare two names for the same observation, including its tick.
    stepper.pause();
    let asked = (hero.clone(), twins.clone());
    let client = move |mut client: Client| {
        let (hero, _) = asked;
        let field = |id: &str| json!({"id": id, "component": "Transform", "path": "translation.y"});
        let entity =
            |client: &mut Client, id: &str| client.call_as::<Value>("entity", json!({"id": id}));
        let by_name = entity(&mut client, "Hero").expect("by name");
        let by_id = entity(&mut client, &hero).expect("by ID");
        let got: f64 = client
            .call_as("get", field("Hero"))
            .expect("a field by name");
        let none = entity(&mut client, "Nobody").expect_err("no such name");
        let two = entity(&mut client, "Twin").expect_err("two with the name");
        // A path may follow the type and `.`, like the fields `entities` takes.
        let set = json!({"operations": [{"set": {"id": "Hero",
            "component": "Transform.translation", "path": "y", "value": 5.0}}]});
        let applied = client.call("apply", set).is_ok();
        let dotted = json!({"id": "Hero", "component": "Transform.translation.y"});
        let dotted: f64 = client.call_as("get", dotted).expect("a dotted field");
        (by_name, by_id, got, none, two, applied && dotted == 5.0)
    };
    let (by_name, by_id, got, none, two, applied) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(by_name, by_id);
    assert_eq!(by_name["name"], "Hero");
    assert_eq!(got, 0.0);
    assert_eq!(none.code, "ecs.no_entity");
    assert!(none.message.contains("Nobody"), "{}", none.message);
    assert_eq!(two.code, "ecs.ambiguous_name");
    assert!(two.message.contains("Twin"), "{}", two.message);
    for id in &twins {
        assert!(two.message.contains(id.as_str()), "{}", two.message);
    }
    assert!(
        applied,
        "an operation names an entity as well, and its path its field"
    );
}

/// Held by the tests that set or read what the run waits on, which `ping` says.
///
/// What the run waits on is the process's, like a window's ([`Waiting`]).
static WAITS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds [`WAITS`] until dropped, even if a test that held it panicked.
fn waits() -> std::sync::MutexGuard<'static, ()> {
    WAITS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A connection opens with hello's challenge. A client under another token finds the game's proof
/// fails. The connection's thread answers `ping` while no frame serves.
#[test]
fn a_connection_says_hello_with_the_token_and_pings_without_frames() {
    let _waits = waits();
    let (_api, session) = started("Api Hello");
    assert_eq!(session.project.as_deref(), Some(Path::new(PROJECT)));
    let wrong = Session {
        token: "0".repeat(32),
        ..session.clone()
    };
    let refused = Client::connect(&wrong, "test", DEADLINE).err();
    let refused = refused.map(|failure| failure.code);
    assert_eq!(refused.as_deref(), Some("api.unproven"));
    let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
    assert_eq!(client.welcome().app, "Api Hello");
    let pulse: Pulse = client.call_as("ping", ()).expect("a pulse");
    // Another test's load may say `loading`: loads are the process's.
    assert_eq!(pulse.frames, 0);
    assert_ne!(pulse.waiting.as_deref(), Some("menu"));
    let waiting = super::super::waiting(Waiting::Menu);
    let pulse: Pulse = client.call_as("ping", ()).expect("a pulse");
    assert_eq!(pulse.waiting.as_deref(), Some("menu"));
    drop(waiting);
}

/// `ping` says `loading` while a load is under way, on any thread, like the render thread's
/// uploads. A wait that's the user's doing comes first.
#[test]
fn ping_says_loading_while_a_load_is_under_way() {
    let _waits = waits();
    let (_api, session) = started("Api Loading");
    let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
    let loads = std::thread::spawn(super::super::loading)
        .join()
        .expect("a load");
    let pulse: Pulse = client.call_as("ping", ()).expect("a pulse");
    assert_eq!(pulse.waiting.as_deref(), Some("loading"));
    let menu = super::super::waiting(Waiting::Menu);
    let pulse: Pulse = client.call_as("ping", ()).expect("a pulse");
    assert_eq!(pulse.waiting.as_deref(), Some("menu"));
    drop((menu, loads));
}

/// A minimized window holds no frames for a session's links, though `ping` names it: the session's
/// frames go on there, so one that hangs is lost like any other.
#[test]
fn a_minimized_window_holds_no_frames_for_links() {
    let _waits = waits();
    let menu = super::super::waiting(Waiting::Menu);
    assert!(super::super::frames_held());
    drop(menu);
    let _minimized = super::super::waiting(Waiting::Minimized);
    let start = std::time::Instant::now();
    // Another test's load or stop may hold them for a moment.
    while super::super::frames_held() {
        assert!(start.elapsed() < DEADLINE, "held by the window");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The game proves it holds the token, and refuses a client that doesn't prove it.
///
/// - The game's proof checks under the session's token and the client's nonce.
/// - A wrong proof, or the game's own handed back, is refused with `api.unauthorized` and the
///   connection closes.
/// - An older client's `hello` with the token is refused with `api.unauthorized`, saying to
///   rebuild. A malformed nonce is refused with `api.bad_request`.
#[test]
fn a_connection_proves_each_side_holds_the_token() {
    let (_api, session) = started("Api Challenge");
    let (_stream, _reader, ours, challenge) = challenged(&session, json!({}));
    let (token, theirs) = (&session.token, &challenge.nonce);
    assert!(gg_api::is_nonce(theirs) && *theirs != ours);
    assert!(gg_api::proves(
        token,
        Side::Game,
        &ours,
        theirs,
        &challenge.proof
    ));
    let wrong = gg_api::proof(&"0".repeat(32), Side::Client, &ours, theirs);
    for proof in [wrong, challenge.proof.clone()] {
        let (mut stream, mut reader, _, _) = challenged(&session, json!({}));
        let refused = said(&stream, &mut reader, "prove", json!({ "proof": proof }));
        let refused = refused.error.map(|failure| failure.code);
        assert_eq!(refused.as_deref(), Some("api.unauthorized"));
        assert!(
            closed(&mut stream),
            "the game kept a connection that didn't prove itself"
        );
    }
    let mut stream = TcpStream::connect(session.address).expect("it connects");
    stream.set_read_timeout(Some(DEADLINE)).expect("a timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
    let old = said(&stream, &mut reader, "hello", json!({"token": token}));
    let old = old.error.expect("refused");
    assert_eq!(old.code, "api.unauthorized");
    assert!(old.message.contains("rebuild"), "{}", old.message);
    assert!(closed(&mut stream));
    let stream = TcpStream::connect(session.address).expect("it connects");
    stream.set_read_timeout(Some(DEADLINE)).expect("a timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
    let short = said(&stream, &mut reader, "hello", json!({"nonce": "00"}));
    let short = short.error.map(|failure| failure.code);
    assert_eq!(short.as_deref(), Some("api.bad_request"));
    // A newer client's field is refused by name, never dropped.
    let stream = TcpStream::connect(session.address).expect("it connects");
    stream.set_read_timeout(Some(DEADLINE)).expect("a timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("a clone"));
    let nonce = gg_api::nonce().expect("a nonce");
    let newer = json!({"nonce": nonce, "newer": true});
    let newer = said(&stream, &mut reader, "hello", newer)
        .error
        .expect("refused");
    assert_eq!(newer.code, "api.unauthorized");
    assert!(newer.message.contains("`newer`"), "{}", newer.message);
}

/// `hello` grants a connection its capabilities. The connection's thread refuses requests beyond
/// them with `api.ungranted`, and an unknown capability with `grant.unknown`.
#[test]
fn a_connection_is_kept_to_what_its_hello_grants() {
    let (_api, session) = started("Api Grants");
    let grant = |names: &[&str]| Some(names.iter().map(|&name| name.to_owned()).collect());
    let unknown = Client::connect_granted(&session, "test", grant(&["reed"]), DEADLINE);
    assert_eq!(
        unknown.err().map(|failure| failure.code).as_deref(),
        Some("grant.unknown")
    );
    let granted = Client::connect_granted(&session, "test", grant(&["read", "view"]), DEADLINE);
    let mut client = granted.expect("it connects");
    let set = json!({"operations": [{"set": {
        "id": "00000000000000ff", "component": "Transform", "path": "", "value": {},
    }}]});
    let note = json!({"code": "test.noted", "message": "noted"});
    for (method, params) in [("apply", set), ("note", note), ("quit", Value::Null)] {
        let refused = client.call(method, params).expect_err(method);
        assert_eq!(
            refused.code, "api.ungranted",
            "{method}: {}",
            refused.message
        );
    }
    let pulse: Pulse = client.call_as("ping", ()).expect("a pulse");
    assert_eq!(pulse.frames, 0);
}

/// Whether the game closed `stream`.
///
/// The game did if the read ends or resets, well before the game would drop a silent connection.
fn closed(stream: &mut TcpStream) -> bool {
    stream
        .set_read_timeout(Some(HELLO_TIMEOUT / 2))
        .expect("a timeout");
    match stream.read(&mut [0]) {
        Ok(read) => read == 0,
        Err(error) => matches!(
            error.kind(),
            io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
        ),
    }
}

/// A `hello` of [`gg_api::MAX_HELLO`] bytes is welcomed. A longer one is refused at once, not after
/// the rest arrives.
#[test]
fn a_hello_longer_than_its_bound_is_refused_unread() {
    let (_api, session) = started("Api Long Hello");
    let nonce = gg_api::nonce().expect("a nonce");
    let hello = |client: &str| {
        let params = json!({"nonce": nonce, "client": client});
        json!({"id": 7, "method": "hello", "params": params}).to_string()
    };
    let longest = hello(&"a".repeat(gg_api::MAX_HELLO - hello("").len()));
    assert_eq!(longest.len(), gg_api::MAX_HELLO);
    let mut stream = TcpStream::connect(session.address).expect("it connects");
    stream.set_read_timeout(Some(DEADLINE)).expect("a timeout");
    stream
        .write_all(format!("{longest}\n").as_bytes())
        .expect("written");
    let answer = gg_api::read_line(&mut BufReader::new(&stream)).expect("an answer");
    let answer: gg_api::Answer = serde_json::from_str(&answer.expect("a line")).expect("JSON");
    assert_eq!((answer.id, answer.error), (7, None));
    let mut stream = TcpStream::connect(session.address).expect("it connects");
    stream
        .write_all(&[b' '; gg_api::MAX_HELLO + 1])
        .expect("written");
    assert!(closed(&mut stream), "the game waited for the rest");
}

/// A `hello` trickling in a byte at a time is cut off at its deadline, even though each byte comes
/// in time.
#[test]
fn a_hello_dripped_a_byte_at_a_time_is_cut_off_at_its_deadline() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("it listens");
    let address = listener.local_addr().expect("its address");
    let mut client = TcpStream::connect(address).expect("it connects");
    client.set_nodelay(true).expect("no delay");
    let (served, _) = listener.accept().expect("accepted");
    let token = "0".repeat(32);
    let hello = format!("{{\"id\":0,\"method\":\"hello\",\"params\":{{\"token\":\"{token}\"}}}}\n");
    // 80 bytes take 800 ms.
    let dripping = thread::spawn(move || {
        for byte in hello.bytes() {
            if client.write_all(&[byte]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
    });
    let mut reader = BufReader::new(served);
    let deadline = Duration::from_millis(80);
    let start = Instant::now();
    let read = read_hello(&mut reader, start + deadline);
    let took = start.elapsed();
    // Ends the client's writes.
    drop(reader);
    dripping.join().expect("the client didn't panic");
    assert_eq!(read, None);
    assert!(
        took >= deadline && took < Duration::from_secs(1),
        "{took:?}"
    );
}

/// At [`MOST_SAYING_HELLO`] unfinished hellos, the game closes the next unread connection.
///
/// It does so until one of those hellos has gone.
#[test]
fn connections_past_the_most_saying_hello_are_refused() {
    let (_api, session) = started("Api Hellos");
    let connect = || TcpStream::connect(session.address).expect("it connects");
    let mut saying: Vec<TcpStream> = (0..MOST_SAYING_HELLO).map(|_| connect()).collect();
    assert!(
        closed(&mut connect()),
        "a connection past the most was served"
    );
    let refused = Client::connect(&session, "test", DEADLINE).err();
    assert!(refused.is_some(), "a client past the most was welcomed");
    drop(saying.pop());
    // After the game sees it go.
    let start = Instant::now();
    let client = loop {
        if let Ok(client) = Client::connect(&session, "test", DEADLINE) {
            break client;
        }
        assert!(start.elapsed() < DEADLINE, "no client was welcomed");
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(client.welcome().app, "Api Hellos");
}

/// A client sending faster than requests are answered is held back at [`gg_api::MOST_IN_FLIGHT`].
///
/// No frame serves here. The game stops reading, so the client's writes block once the loopback's
/// buffers fill.
#[test]
fn a_client_that_sends_faster_than_its_answers_go_is_held_back() {
    let (_api, session) = started("Api In Flight");
    let (mut stream, _) = said_hello(&session);
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .expect("a timeout");
    // 64 MiB, far beyond the loopback's buffers, in chunks, so each write waits only for the game.
    let status = "{\"id\":1,\"method\":\"status\"}\n";
    let chunk = status.repeat((64 << 10) / status.len());
    let mut sent = 0;
    let held = loop {
        if sent >= 64 << 20 {
            break None;
        }
        if let Err(error) = stream.write_all(chunk.as_bytes()) {
            break Some(error.kind());
        }
        sent += chunk.len();
    };
    let held = held
        .is_some_and(|kind| matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut));
    assert!(
        held,
        "the game read {sent} bytes of requests it didn't answer"
    );
}

/// Hands events to `events`.
///
/// Until `most` came, has its client send another `input` once the game has passed it to the main
/// loop (`wakes`).
struct Sending {
    stream: TcpStream,
    wakes: Receiver<()>,
    events: Rc<Cell<usize>>,
    most: usize,
}

impl crate::Layer for Sending {
    fn event(&mut self, _: &mut Context, _: &Event<'_>) -> std::ops::ControlFlow<()> {
        self.events.set(self.events.get() + 1);
        if self.events.get() < self.most {
            let input = json!({"id": 1, "method": "input", "params": {"events": ["cursor_left"]}});
            (self.stream)
                .write_all(format!("{input}\n").as_bytes())
                .expect("written");
            self.wakes.recv_timeout(DEADLINE).expect("passed on");
        }
        std::ops::ControlFlow::Continue(())
    }
}

/// A frame answers requests that came before it started.
///
/// Later requests wait for the next frame, so a client that keeps sending can't stall a frame.
#[test]
fn a_frame_answers_the_requests_that_came_before_it_started() {
    let (mut api, session) = started("Api Frames Go On");
    let (passed, wakes) = mpsc::channel();
    api.set_waker(Box::new(move || {
        let _ = passed.send(());
    }));
    let (mut stream, mut answers) = said_hello(&session);
    let input = json!({"id": 1, "method": "input", "params": {"events": ["cursor_left"]}});
    stream
        .write_all(format!("{input}\n").as_bytes())
        .expect("written");
    wakes.recv_timeout(DEADLINE).expect("passed on");
    let events = Rc::new(Cell::new(0));
    let mut stack = Stack::default();
    stack.push_layer(Sending {
        stream: stream.try_clone().expect("a clone"),
        wakes,
        events: events.clone(),
        most: 3,
    });
    let mut cx = Context::seeded(13);
    let mut stepper = Stepper::default();
    for frame in 1..=3 {
        api.serve(&mut cx, &mut stack, &mut stepper);
        assert_eq!(
            events.get(),
            frame,
            "the frame answered those that came after it started"
        );
        let answer = gg_api::read_line(&mut answers).expect("an answer");
        assert_eq!(answer.as_deref(), Some("{\"id\":1,\"result\":{}}"));
    }
}

/// Requests need their own capability, or `read` or `write` of the one type named (see gg-api).
#[test]
fn a_request_needs_what_its_method_and_the_types_it_names_need() {
    let grant = Grant::parse(["read:Transform", "view", "write:Sprite"]).expect("a grant");
    let path = std::env::temp_dir().join("granted.png");
    let set = |component: &str| {
        json!({"operations": [{"set": {
            "id": "00000000000000ff", "component": component, "path": "", "value": {},
        }}]})
    };
    let get = |component: &str| json!({"id": "00000000000000ff", "component": component});
    let delete = json!({"operations": [{"delete": {"id": "00000000000000ff"}}]});
    let mut guarded = set("Sprite");
    guarded["expect"] = json!({"value": {}});
    let mut revision = set("Sprite");
    revision["if_revision"] = json!("previous");
    let mut preview = set("Sprite");
    preview["preview"] = json!(true);
    let asked = [
        ("status", Value::Null, None),
        ("get", get("Transform"), None),
        ("get", get("Sprite"), Some("read:Sprite")),
        ("explain", get("Transform.translation.x"), None),
        ("explain", get("Sprite.color"), Some("read:Sprite")),
        (
            "explain",
            json!({"id": "Hero", "component": "Transform"}),
            Some("read:Name"),
        ),
        ("entities", Value::Null, Some("read")),
        ("capture", Value::Null, None),
        ("capture", json!({ "path": path }), Some("files")),
        ("spectrogram", json!({"sound": "a.wav"}), Some("read")),
        (
            "fit_sound",
            json!({"sound": "a.wav", "path": "a.sound"}),
            Some("read"),
        ),
        ("viewport", Value::Null, None),
        ("apply", set("Sprite"), None),
        ("apply", guarded, Some("read:Sprite")),
        ("apply", preview, Some("read")),
        ("apply", revision, Some("read")),
        ("apply", set("Transform"), Some("write:Transform")),
        ("apply", delete, Some("write")),
        (
            "save_prefab",
            json!({"id": "00000000000000ff"}),
            Some("write"),
        ),
        ("undo", Value::Null, Some("write")),
        ("step", json!({"ticks": 1}), Some("play")),
        ("snapshot", Value::Null, Some("snapshot")),
        ("quit", Value::Null, Some("quit")),
        ("world_to_screen", json!({"point": [0, 0, 0]}), None),
        ("world_to_screen", json!({"entity": "Hero"}), Some("read")),
        ("overlays", Value::Null, None),
    ];
    granted_as(&grant, asked);
    let grant = Grant::parse(["read", "input"]).expect("a grant");
    let aim = |at: Value| json!({"events": [{"aim": at}]});
    let asked = [
        ("spectrogram", json!({"sound": "a.wav"}), Some("files")),
        (
            "spectrogram",
            json!({"sound": "a.wav", "path": path}),
            Some("files"),
        ),
        ("input", json!({"events": ["cursor_left"]}), None),
        (
            "input",
            json!({"events": ["cursor_left"], "hold": 2}),
            Some("play"),
        ),
        ("input", json!({"events": [{"wait": 2}]}), Some("play")),
        ("press", json!({"node": "play"}), None),
        ("press", json!({"node": "play", "ticks": 2}), Some("play")),
        ("input", aim(json!("Hero")), Some("view")),
        ("input", aim(json!([0, 0, 0])), Some("view")),
        ("apply", json!({"operations": []}), Some("write")),
        ("snapshot", json!({ "path": path }), Some("snapshot")),
        ("ping", Value::Null, None),
        ("note", Value::Null, Some("note")),
    ];
    granted_as(&grant, asked);
    let grant = Grant::parse(["read", "files"]).expect("a grant");
    granted_as(
        &grant,
        [
            ("spectrogram", json!({"sound": "a.wav"}), None),
            ("spectrogram", json!({"sound": "a.wav", "path": path}), None),
        ],
    );
    let grant = Grant::parse(["input", "view"]).expect("a grant");
    granted_as(&grant, [("input", aim(json!("Hero")), Some("read"))]);
}

/// Only the handshake, ping and status go through without a capability.
#[test]
fn each_method_requires_every_capability_it_lists() {
    for method in gg_api::METHOD_TABLE {
        let name = method.name;
        let needs = method_needs(name);
        assert_eq!(
            needs.is_empty(),
            matches!(name, "hello" | "prove" | "ping" | "status"),
            "{name}"
        );
        let enough = Grant::parse(method.needs).unwrap();
        granted(&enough, name, &needs).expect(name);
        for missing in method.needs {
            let rest = Grant::parse(method.needs.iter().filter(|&need| need != missing)).unwrap();
            let refusal = granted(&rest, name, &needs).expect_err(name);
            assert_eq!(refusal.code, "api.ungranted");
            assert!(
                refusal
                    .message
                    .starts_with(&format!("`{name}` needs `{missing}`,"))
            );
        }
    }
}

/// Checks `grant` refuses each request of `asked` with `api.ungranted` for the capability named,
/// or takes it for none.
///
/// The connection's own methods need their method's capabilities. The rest need what their parsed
/// call needs.
fn granted_as<'a>(
    grant: &Grant,
    asked: impl IntoIterator<Item = (&'a str, Value, Option<&'a str>)>,
) {
    for (method, params, needed) in asked {
        let request = Request {
            id: 1,
            method: method.to_owned(),
            params,
            key: None,
            again: false,
        };
        let needs = if OWN.contains(&method) {
            method_needs(method)
        } else {
            needs(method, &parse(&request).expect("a call"))
        };
        let refused = granted(grant, method, &needs).err();
        let named = needed.map(|needed| format!("`{method}` needs `{needed}`,"));
        let message = refused.map(|failure| (failure.code, failure.message));
        match (named, message) {
            (None, None) => {}
            (Some(named), Some((code, message))) => {
                assert_eq!(code, "api.ungranted");
                assert!(message.starts_with(&named), "{message}");
            }
            (named, message) => panic!("{method}: {named:?}, {message:?}"),
        }
    }
}

/// What [`a_client_debugs_a_script_while_the_game_waits_at_its_stop`]'s client gets.
struct Debugged {
    before: gg_api::Debugging,
    stopped: gg_api::Debugging,
    pulse: Pulse,
    stepped: gg_api::Debugging,
    gone_on: gg_api::Debugging,
    refused: Vec<String>,
}

/// A client sets a script breakpoint, waits for the game to stop there, steps a line, clears the
/// breakpoint and resumes.
///
/// `ping` says the game stopped while the main thread waits in the tick. Wrong requests get a
/// code.
#[test]
fn a_client_debugs_a_script_while_the_game_waits_at_its_stop() {
    let _waits = waits();
    let (mut api, session) = started("Api Debug");
    let dir = Scratch::new("api-debug");
    let (mut cx, mut host) = counting(&api, &dir);
    let pinging = session.clone();
    let client = move |mut client: Client| {
        let mut debug = |params: Value| -> gg_api::Debugging {
            client.call_as("debug", params).expect("an answer")
        };
        let before = debug(json!({}));
        let lines = json!({"script": "scripts/count.luau", "lines": [4]});
        let stopped = debug(json!({"breakpoints": lines, "wait_ms": 10_000}));
        let mut pinged = Client::connect(&pinging, "pinger", DEADLINE).expect("it connects");
        let pulse = pinged.call_as("ping", ()).expect("a pulse");
        let stepped = debug(json!({"action": "step_over", "wait_ms": 10_000}));
        let none = json!({"script": "scripts/count.luau", "lines": []});
        let gone_on = debug(json!({"breakpoints": none, "action": "continue"}));
        let refused = [
            json!({"action": "continue"}),
            json!({"breakpoints": {"script": "", "lines": [1]}}),
            json!({"breakpoints": {"script": "scripts/count.luau", "lines": [0]}}),
            json!({"wait_ms": 10_001}),
            json!({"action": "nope"}),
        ];
        let refused = (refused.into_iter())
            .map(|params| client.call("debug", params).expect_err("refused").code)
            .collect();
        Debugged {
            before,
            stopped,
            pulse,
            stepped,
            gone_on,
            refused,
        }
    };
    let got = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        client,
        |_, cx, _| {
            cx.script.hosts.place();
            host.run(cx.world_mut());
        },
    );
    assert_eq!(got.before.scripts, ["scripts/count.luau"]);
    assert_eq!((got.before.stopped, got.before.stops), (None, 0));
    let stop = got.stopped.stopped.expect("stopped");
    let at = |stop: &gg_api::Stop| (stop.why, stop.frames[0].line);
    assert_eq!(at(&stop), (gg_api::StopReason::Breakpoint, 4));
    let placed = &got.stopped.breakpoints;
    assert_eq!((placed[0].line, placed[0].placed), (4, Some(4)));
    assert_eq!(got.pulse.waiting.as_deref(), Some("breakpoint"));
    let stepped = got.stepped.stopped.expect("stopped");
    assert_eq!(at(&stepped), (gg_api::StopReason::Step, 5));
    let n = |stop: &gg_api::Stop| {
        let locals = &stop.frames[0].locals;
        let n = locals
            .iter()
            .find(|local| local.name == "n")
            .expect("a local");
        n.value.as_f64().expect("a number")
    };
    assert_eq!(n(&stepped), n(&stop) + 1.0, "its line ran");
    assert_eq!((got.gone_on.stopped, got.gone_on.stops), (None, 2));
    assert!(got.gone_on.breakpoints.is_empty());
    assert_eq!(
        got.refused,
        [
            "script.not_stopped",
            "api.bad_params",
            "api.bad_params",
            "api.bad_params",
            "api.bad_params",
        ]
    );
}

/// A context rooted in `dir` whose host runs `scripts/count.luau` for an entity.
///
/// The script counts at line 4 each tick. Its stops are `api`'s debugger's.
fn counting(api: &Api, dir: &Scratch) -> (Context, crate::Scripts) {
    fs::create_dir_all(dir.0.join("scripts")).expect("a directory");
    let path = dir.0.join("scripts/count.luau");
    let script = "local Count = gg.declare(\"Count\", { n = 0 })\n\
            function Count.tick(entity, dt)\n\
                local n = entity[Count.n]\n\
                n = n + 1\n\
                entity[Count.n] = n\n\
            end\n\
            return Count\n";
    fs::write(&path, script).expect("written");
    let mut cx = Context::seeded(1).root(&dir.0);
    cx.script.hosts.debug(api.debugger());
    let mut host = crate::Scripts::new().expect("Luau starts");
    host.load(&mut cx, &path).expect("the script loads");
    let world = cx.world_mut();
    let counted = world.spawn(());
    world.add_default(counted, "Count").expect("added");
    (cx, host)
}

/// What [`a_stop_no_client_asks_about_goes_on_with_its_breakpoints_cleared`]'s client gets.
struct Unattended {
    stopped: gg_api::Debugging,
    pulse: Pulse,
    later: Pulse,
    after: gg_api::Debugging,
    refused: gg_api::Failure,
}

/// A client sets a breakpoint, sees the game stop there, and asks nothing more, like a client that
/// ended.
///
/// Once the lease passes, the script goes on and every breakpoint is cleared. `ping` stops saying
/// the game waits, frames count on, and a continue says why nothing has stopped.
#[test]
fn a_stop_no_client_asks_about_goes_on_with_its_breakpoints_cleared() {
    let _waits = waits();
    let (mut api, session) = started("Api Unattended");
    api.debugger().lease(Duration::from_millis(1_500));
    let dir = Scratch::new("api-unattended");
    let (mut cx, mut host) = counting(&api, &dir);
    let pinging = session.clone();
    let client = move |mut client: Client| {
        let lines = json!({"script": "scripts/count.luau", "lines": [4]});
        let asked = json!({"breakpoints": lines, "wait_ms": 10_000});
        // Connected before the stop: a connection takes tens of ms on a loaded machine, and the
        // lease runs from the `debug` answer.
        let mut pinged = Client::connect(&pinging, "pinger", DEADLINE).expect("it connects");
        let stopped = client.call_as("debug", asked).expect("an answer");
        let pulse: Pulse = pinged.call_as("ping", ()).expect("a pulse");
        let waited = Instant::now();
        let later = loop {
            let next: Pulse = pinged.call_as("ping", ()).expect("a pulse");
            if next.waiting.as_deref() != Some("breakpoint") && next.frames > pulse.frames {
                break next;
            }
            assert!(
                waited.elapsed() < DEADLINE,
                "stop never lapsed after its lease: {next:?}"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        let after = client.call_as("debug", json!({})).expect("an answer");
        let go_on = json!({"action": "continue"});
        let refused = client.call("debug", go_on).expect_err("refused");
        Unattended {
            stopped,
            pulse,
            later,
            after,
            refused,
        }
    };
    let got = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        client,
        |_, cx, _| {
            cx.script.hosts.place();
            host.run(cx.world_mut());
        },
    );
    let stop = got.stopped.stopped.expect("stopped");
    assert_eq!((stop.number, stop.frames[0].line), (1, 4));
    assert_eq!(got.pulse.waiting.as_deref(), Some("breakpoint"));
    // Another test's load may say `loading`: loads are the process's.
    assert_ne!(got.later.waiting.as_deref(), Some("breakpoint"));
    assert!(got.later.frames > got.pulse.frames, "frames count on");
    assert_eq!((got.after.stopped, got.after.stops), (None, 1));
    assert!(got.after.breakpoints.is_empty());
    assert_eq!(got.refused.code, "script.not_stopped");
    assert!(
        got.refused.message.contains("no `debug` asked"),
        "{}",
        got.refused.message
    );
}

/// A request with a key is done once.
///
/// Sent again with that key, even from another connection, it gets the first's answer, and nothing
/// more is done. A request with another key is done again.
#[test]
fn a_request_sent_again_with_its_key_is_answered_not_done_again() {
    let (mut api, session) = started("Api Keyed");
    let mut cx = Context::seeded(1);
    let again = session.clone();
    let client = move |mut client: Client| {
        let status =
            |client: &mut Client| -> Status { client.call_as("status", ()).expect("a status") };
        let _: Status = client.call_as("pause", ()).expect("paused");
        let before = status(&mut client).ticks;
        let step = || json!({"ticks": 2});
        let first = client
            .call_keyed("step", step(), Some("k1"))
            .expect("stepped");
        let mut other = Client::connect(&again, "other", DEADLINE).expect("it connects");
        let second = other
            .call_keyed("step", step(), Some("k1"))
            .expect("answered");
        let after = status(&mut client).ticks;
        let third = client
            .call_keyed("step", step(), Some("k2"))
            .expect("stepped");
        let last = status(&mut client).ticks;
        (
            before,
            first.get().to_owned(),
            second.get().to_owned(),
            after,
            third.get().to_owned(),
            last,
        )
    };
    let (before, first, second, after, third, last) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(first, second, "the first's answer");
    assert_eq!(after, before + 2, "stepped once");
    assert_ne!(third, first);
    assert_eq!(last, before + 4, "another key steps again");
}

/// A kept answer goes only to a connection granted its request.
///
/// A connection kept to `read` sends a `step` and a `note` with the keys another connection's
/// were answered for. Each is refused with `api.ungranted`, sent anew or again, and nothing more is
/// done. The connection that made them still gets their answers.
#[test]
fn a_kept_answer_goes_only_where_its_request_is_granted() {
    let (mut api, session) = started("Api Keyed Grants");
    let mut cx = Context::seeded(1);
    let other = session.clone();
    let client = move |mut client: Client| {
        let ticks = |client: &mut Client| -> u64 {
            let status: Status = client.call_as("status", ()).expect("a status");
            status.ticks
        };
        let _: Status = client.call_as("pause", ()).expect("paused");
        let step = || json!({"ticks": 2});
        let note = || json!({"code": "test.noted", "level": "info", "message": "noted"});
        let stepped = client
            .call_keyed("step", step(), Some("s"))
            .expect("stepped");
        let noted = client.call_keyed("note", note(), Some("n")).expect("noted");
        let before = ticks(&mut client);
        let grant = Some(vec!["read".to_owned()]);
        let mut reader =
            Client::connect_granted(&other, "reader", grant, DEADLINE).expect("it connects");
        let refused = [
            reader.call_keyed("step", step(), Some("s")),
            reader.call_again("step", step(), "s"),
            reader.call_keyed("note", note(), Some("n")),
            reader.call_again("note", note(), "n"),
        ];
        let refused: Vec<String> = (refused.into_iter())
            .map(|answer| answer.expect_err("refused").code)
            .collect();
        let after = ticks(&mut client);
        let kept = client.call_again("step", step(), "s").expect("kept");
        (
            refused,
            before,
            after,
            stepped.get() == kept.get(),
            noted.get().to_owned(),
        )
    };
    let (refused, before, after, kept, noted) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(refused, ["api.ungranted"; 4]);
    assert_eq!(after, before, "nothing more stepped");
    assert!(kept, "the granted connection still gets its answer");
    assert_eq!(noted, "{}");
}

/// A status read without full `read` cannot retrieve peer hashes from a cached answer.
#[test]
fn a_kept_status_shows_peer_comparisons_only_with_read() {
    let (mut api, session) = started("Api Peer Status");
    let mut stack = Stack::default();
    let net = Net::Join(crate::args::Endpoint::Address("127.0.0.1:9".to_owned()));
    let code = crate::net::TESTED;
    stack.lockstep(Lockstep::start(&net, code, "Tested", crate::net::BUILD, &[]).expect("joining"));
    let other = session.clone();
    let client = move |mut full: Client| {
        let grant = Some(vec!["read:Transform".to_owned(), "view".to_owned()]);
        let mut narrow =
            Client::connect_granted(&other, "reader", grant, DEADLINE).expect("it connects");
        let read = |client: &mut Client| {
            let answer = client
                .call_keyed("status", Value::Null, Some("peers"))
                .expect("a status");
            serde_json::from_str::<Status>(answer.get())
                .expect("a status")
                .peers
        };
        (read(&mut full), read(&mut narrow))
    };
    let (full, narrow) = serving(
        &mut api,
        &mut Context::seeded(1),
        &mut stack,
        &mut Stepper::default(),
        session,
        client,
        |_, _, _| {},
    );
    assert!(!full.expect("a joiner").connected);
    assert_eq!(narrow, None);
}

/// A request whose key is under way waits for that request's answer, and gets it too.
///
/// A request of another method with the key is apart. The oldest answered key goes once
/// [`gg_api::KEPT_KEYS`] more are answered, while a key under way stays. A request sent again with
/// the gone key is refused, doing nothing.
#[test]
fn a_request_whose_key_is_under_way_gets_that_ones_answer() {
    let keyed = Arc::new(Mutex::new(Keyed::default()));
    let (to, answers) = mpsc::channel();
    let all = Grant::all();
    let take = |method: &str, key: &str, id| {
        Keyed::take(
            &keyed,
            method,
            key,
            &Value::Null,
            &all,
            false,
            reply(id, &to),
        )
    };
    let waiting = take("step", "w", 0).expect("not kept yet");
    let first = take("step", "k", 1).expect("not kept yet");
    assert!(take("step", "k", 2).is_none());
    assert!(answers.try_recv().is_err(), "nothing answered yet");
    first.send(Ok("7".to_owned()));
    let mut lines: Vec<String> = answers.try_iter().map(|(line, _)| line).collect();
    lines.sort();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].contains("\"id\":1") && lines[1].contains("\"id\":2"),
        "{lines:?}"
    );
    assert!(
        lines.iter().all(|line| line.contains("\"result\":7")),
        "{lines:?}"
    );
    assert!(take("step", "k", 3).is_none());
    assert!(answers.try_recv().is_ok(), "answered as it was");
    assert!(take("viewport", "k", 4).is_some(), "another method's");
    for key in 0..gg_api::KEPT_KEYS {
        let reply = take("step", &key.to_string(), 5).expect("not kept yet");
        reply.send(Ok("0".to_owned()));
    }
    let again = Keyed::take(&keyed, "step", "k", &Value::Null, &all, true, reply(6, &to));
    assert!(again.is_none(), "not done again");
    let refused = answers
        .try_iter()
        .last()
        .map(|(line, _)| line)
        .unwrap_or_default();
    assert!(refused.contains("api.forgotten"), "{refused}");
    assert!(take("step", "k", 7).is_some(), "forgotten, so done anew");
    assert!(take("step", "w", 7).is_none(), "still under way");
    drop(waiting);
}

/// The `n` of each event `read` read.
fn numbers(read: &LogEvents) -> Vec<u64> {
    let events = read.events.iter().map(|event| {
        let event: Value = serde_json::from_str(event.get()).expect("an object");
        event["n"].as_u64().expect("its number")
    });
    events.collect()
}

/// Following logs works while no frame serves.
///
/// It reads events at a level and above, from the oldest or the last few, plus new ones as they
/// arrive. Another run's cursor reads from the oldest. Wrong requests get a code.
#[test]
fn a_client_follows_the_logs_without_frames() {
    let events: &'static Events = Box::leak(Box::default());
    let (_api, session) = started_keeping("Api Logs", events);
    let line = |n: u64, level: Level| format!(r#"{{"level":"{level}","n":{n}}}"#);
    for (n, level) in [Level::INFO, Level::WARN, Level::DEBUG]
        .into_iter()
        .enumerate()
    {
        events.push(level, &line(n as u64, level));
    }
    let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
    let all: LogEvents = client.call_as("logs", ()).expect("the events");
    assert_eq!(numbers(&all), [0, 1, 2]);
    assert_eq!((all.next, all.end, all.missed), (3, 3, 0));
    let warned: LogEvents =
        (client.call_as("logs", json!({"level": "warn"}))).expect("the warnings");
    assert_eq!((numbers(&warned), warned.next), (vec![1], 3));
    let last: LogEvents = client
        .call_as("logs", json!({"last": 1}))
        .expect("the last");
    assert_eq!(numbers(&last), [2]);
    assert_eq!(last.run, all.run, "one run's");

    let pusher = thread::spawn(move || {
        thread::sleep(Duration::from_millis(50));
        events.push(Level::ERROR, &line(3, Level::ERROR));
    });
    let next = json!({"from": all.next, "run": all.run, "level": "error", "wait_ms": 10_000});
    let start = Instant::now();
    let waited: LogEvents = client.call_as("logs", next).expect("the next");
    pusher.join().expect("the pusher didn't panic");
    assert!(start.elapsed() < DEADLINE, "answered as it came");
    assert_eq!((numbers(&waited), waited.next), (vec![3], 4));

    let other = json!({"from": waited.next, "run": all.run ^ 1});
    let other: LogEvents = client.call_as("logs", other).expect("the events");
    assert_eq!(numbers(&other), [0, 1, 2, 3]);
    for refused in [json!({"level": "loud"}), json!({"wait_ms": 10_001})] {
        let code = client
            .call("logs", refused.clone())
            .err()
            .map(|failure| failure.code);
        assert_eq!(code.as_deref(), Some("api.bad_params"), "{refused}");
    }
}

/// The readings of the machine a run [`started`] keeps: three, a second apart, the second on its
/// battery and the third hot.
fn readings() -> [crate::system::Reading; 3] {
    use crate::system::{Process, Reading, Thermal};
    let reading = |at: u64, busy: f32| Reading {
        at_ms: at * 1000,
        over_ms: 1000,
        cpu_busy: Some(busy),
        others: vec![Process {
            pid: 7,
            name: "indexer".to_owned(),
            cpu: busy / 2.0,
        }],
        on_battery: Some(at == 1),
        thermal: Some(if at == 2 {
            Thermal::Heavy
        } else {
            Thermal::Nominal
        }),
        ..Reading::default()
    };
    [reading(0, 0.25), reading(1, 0.5), reading(2, 0.75)]
}

/// The connection's thread answers `system` from the run's readings while no frame serves: the
/// last few and all of them summed up.
#[test]
fn a_client_reads_the_machine_without_frames() {
    use gg_api::system::{Readings, Thermal};
    let (_api, session) = started("Api System");
    let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
    let readings: Readings = client
        .call_as("system", json!({"last": 2}))
        .expect("readings");
    let at: Vec<u64> = readings
        .recent
        .iter()
        .map(|reading| reading.at_ms)
        .collect();
    assert_eq!((at, readings.kept), (vec![1000, 2000], 3));
    assert_eq!(readings.start.map(|start| start.at_ms), Some(0));
    assert_eq!(readings.now.map(|now| now.at_ms), Some(2000));
    let run = readings.run;
    assert_eq!((run.readings, run.cpu_busy.mean), (3, Some(0.5)));
    assert_eq!(
        (run.thermal_worst, run.on_battery),
        (Some(Thermal::Heavy), Some(true))
    );
    let busiest = run.other_cpu_max.expect("another process");
    assert_eq!((busiest.name.as_str(), busiest.cpu), ("indexer", 0.375));
    let all: Readings = client.call_as("system", Value::Null).expect("readings");
    assert_eq!(all.recent.len(), 3);
    for refused in [json!({"last": 301}), json!({"every": 1})] {
        let code = client.call("system", refused.clone()).err();
        let code = code.map(|failure| failure.code);
        assert_eq!(code.as_deref(), Some("api.bad_params"), "{refused}");
    }

    // A run that reads none of the machine says so.
    let app = "Api No System";
    let events: &'static Events = Box::leak(Box::default());
    let _api = Api::start(app, (false, None), None, events, None, None, None).expect("started");
    let file = crate::beside_exe("sessions").join(Session::file_name(app, std::process::id()));
    let session = serde_json::from_slice(&fs::read(file).expect("the session file"));
    let session: Session = session.expect("a session");
    let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
    let refused = client
        .call("system", Value::Null)
        .err()
        .map(|failure| failure.code);
    assert_eq!(refused.as_deref(), Some(codes::API_NO_SYSTEM.as_str()));
}

/// The connection's thread answers a note while no frame serves.
///
/// Non-notes get a code: an error's level, another code shape, no message, or too long.
#[test]
fn a_client_notes_an_event_without_frames_or_is_refused() {
    let (_api, session) = started("Api Notes");
    let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
    let note = |code: &str, level: &str, message: &str| {
        json!({
            "code": code,
            "level": level,
            "message": message,
        })
    };
    let mut noted = note("gg.patch_failed", "warn", "A patch didn't build");
    noted["fields"] = json!({"files": ["src/main.rs"]});
    let answer = client.call("note", noted).expect("noted");
    assert_eq!(answer.get(), "{}");
    let long = "x".repeat(gg_api::MOST_NOTE + 1);
    let with = |key: &str, value: Value| {
        let mut note = note("gg.patch_failed", "info", "m");
        note[key] = value;
        note
    };
    for refused in [
        note("gg.patch_failed", "error", "m"),
        note("gg", "info", "m"),
        note("Gg.patch_failed", "info", "m"),
        note("gg..patch_failed", "info", "m"),
        note("gg.patch-failed", "info", "m"),
        note("gg.1patch", "info", "m"),
        note(
            &format!("gg.{}", "x".repeat(gg_api::MOST_NOTE_CODE)),
            "info",
            "m",
        ),
        note("gg.patch_failed", "info", ""),
        note("gg.patch_failed", "info", &long),
        with("fields", json!(["src/main.rs"])),
        with("fields", json!({"files": long})),
        with("by", json!("me")),
        json!({"code": "gg.patch_failed", "level": "info"}),
        Value::Null,
    ] {
        let code = client.call("note", refused.clone()).err();
        let code = code.map(|failure| failure.code);
        assert_eq!(code.as_deref(), Some("api.bad_params"), "{refused}");
    }
}

/// A JSON layer's event lines, as the run's log has them.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Written {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut written = self.0.lock().expect("no thread panics holding it");
        written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A note is logged like any event.
///
/// Its event has the level, code, message, the client, and the note's fields (if any) as one JSON
/// text field.
#[test]
fn a_note_is_logged_at_its_level_as_its_clients() {
    let written = Written::default();
    let writer = written.clone();
    let json = tracing_subscriber::fmt::layer()
        .json()
        .flatten_event(true)
        .with_writer(move || writer.clone());
    let _logged = crate::testing::logged_with(json);
    let warned = json!({"code": "gg.attach_changed", "level": "warn",
        "message": "A layer's attach changed", "fields": {"files": ["src/main.rs"]}});
    assert_eq!(note(&warned, "gg").as_deref(), Ok("{}"));
    let told = json!({"code": "agent.checked", "level": "info", "message": "Checked"});
    assert_eq!(note(&told, "claude-code").as_deref(), Ok("{}"));
    let text = written
        .0
        .lock()
        .expect("no thread panics holding it")
        .clone();
    let text = String::from_utf8(text).expect("UTF-8");
    let lines: Vec<Value> = (text.lines())
        .map(|line| serde_json::from_str(line).expect("an event"))
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    let field = |line: &Value, name: &str| line.get(name).cloned().unwrap_or(Value::Null);
    let logged =
        |line: &Value| ["level", "code", "message", "client"].map(|name| field(line, name));
    let expected = [
        "WARN",
        "gg.attach_changed",
        "A layer's attach changed",
        "gg",
    ];
    assert_eq!(logged(&lines[0]), expected.map(Value::from));
    let fields = field(&lines[0], "fields");
    let fields = fields.as_str().expect("JSON text");
    let fields: Value = serde_json::from_str(fields).expect("JSON");
    assert_eq!(fields, json!({"files": ["src/main.rs"]}));
    let expected = ["INFO", "agent.checked", "Checked", "claude-code"];
    assert_eq!(logged(&lines[1]), expected.map(Value::from));
    assert_eq!(field(&lines[1], "fields"), Value::Null, "none given");
}

/// Accepted edits at the same tick get distinct numbers across authors. An empty edit, a
/// refusal and a retry leave no new number. A crash's log holds no values from the edits.
#[test]
fn a_receipt_identifies_each_accepted_edit_once() {
    let written = Written::default();
    let writer = written.clone();
    let json = tracing_subscriber::fmt::layer()
        .json()
        .flatten_event(true)
        .with_writer(move || writer.clone());
    let _logged = crate::testing::logged_with(json);
    let (mut api, session) = started("Api Receipts");
    let second = session.clone();
    let mut cx = Context::seeded(3);
    let hero = cx.world_mut().spawn((Name("Hero".to_owned()),));
    let id = cx.world().id(hero).expect("alive").to_string();
    let mut stepper = Stepper::default();
    stepper.pause();
    let client = move |mut client: Client| {
        let empty = client
            .call_as::<Applied>("apply", json!({"operations": []}))
            .expect("empty");
        assert_eq!(empty.edit, None);
        let op = json!({"set": {"id": id, "component": "Name.0", "value": "private value"}});
        let request = json!({"operations": [op]});
        let first = client
            .call_keyed("apply", request.clone(), Some("abc"))
            .expect("set");
        let retry = client.call_again("apply", request, "abc").expect("retry");
        assert_eq!(first.get(), retry.get());
        let first: Applied = serde_json::from_str(first.get()).expect("applied");
        let invalid = json!({"operations": [op, {"delete": {"id": "0000000000000001"}}]});
        client.call("apply", invalid).expect_err("refused");
        let mut other = Client::connect(&second, "other", DEADLINE).expect("connected");
        let batch = json!({"operations": [op, op], "play": true});
        let second = other.call_as::<Applied>("apply", batch).expect("batch");
        [first, second]
    };
    let [first, second] = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(first.ticks, second.ticks);
    assert_eq!(first.pid, Some(std::process::id()));
    assert_eq!(first.pid, second.pid);
    assert_eq!([first.edit, second.edit], [Some(1), Some(2)]);
    let bytes = written.0.lock().expect("logged");
    let text = std::str::from_utf8(&bytes).expect("text");
    let edits: Vec<_> = text
        .lines()
        .filter(|line| line.contains(gg_api::events::API_APPLIED))
        .map(|line| {
            assert!(!line.contains("private value"));
            serde_json::from_str::<gg_api::events::AcceptedEdit>(line).expect("receipt")
        })
        .collect();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].author, "test");
    assert!(edits[0].operation.contains("Name.0"));
    assert_eq!((edits[1].edit, edits[1].count, edits[1].play), (2, 2, true));
    assert_eq!(edits[1].author, "other");
}

/// A refused guard changes neither world. A trial can be kept if both values still match.
#[test]
fn a_guarded_set_checks_both_worlds_before_editing_either() {
    let (mut api, session) = started("Api Guarded Set");
    let second = session.clone();
    let mut cx = Context::seeded(1);
    let hero = cx.world_mut().spawn(Transform::IDENTITY);
    let id = cx.world().id(hero).expect("alive").to_string();
    let mut stack = Stack::default();
    stack.play(&mut cx, 0);
    cx.world_mut()
        .insert(hero, Name("Hero".to_owned()))
        .expect("named only in play");
    let mut stepper = Stepper::default();
    stepper.pause();
    let client = move |mut client: Client| {
        let mut other = Client::connect(&second, "other", DEADLINE).expect("connected");
        let field = json!({"id": id, "component": "Transform.translation.x"});
        let set = |x: i32, expect: Value, play: bool| {
            let mut set = field.clone();
            set["value"] = json!(x);
            json!({"operations": [{"set": set}], "expect": expect, "play": play})
        };
        let stale = set(12, json!({"value": 0}), false);
        let request = set(14, json!({"value": 0}), false);
        other.call("apply", request).expect("other set");
        let refused = client.call("apply", stale).expect_err("changed");
        assert_eq!(refused.code, "api.stale_value");
        assert_eq!(
            refused.about.unwrap().field.as_deref(),
            Some("translation.x")
        );
        let trial = set(12, json!({"value": 14}), true);
        client.call("apply", trial).expect("trial");
        let stale = set(20, json!({"value": 12}), false);
        let refused = client.call("apply", stale).expect_err("authored differs");
        assert_eq!(refused.code, "api.stale_value");
        assert!(refused.message.contains("scene as edited"));
        let mut keep = set(12, json!({"value": 12, "authored": 14}), false);
        keep["operations"][0]["set"]["id"] = json!("Hero");
        let kept = client.call_as::<Applied>("apply", keep).expect("kept");
        assert!(kept.not_kept.is_none());
        assert_eq!(kept.edit, Some(3), "refusals consumed no edit number");
        client.call("stop", Value::Null).expect("stopped");
        let x = |c: &mut Client| c.call_as::<f64>("get", field.clone()).expect("x");
        assert_eq!(x(&mut client), 12.0);
        client.call("undo", Value::Null).expect("undone");
        assert_eq!(x(&mut client), 14.0);
        let next = client
            .call_as::<Option<gg_api::Edit>>("undo", ())
            .expect("undo");
        assert!(next.is_none(), "no trial or refusal in the authored log");
    };
    serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
}

/// One gesture's sets undo as one edit, of one or several entities and fields.
///
/// Each apply of a gesture holds sets of one field, never two sets of one entity.
#[test]
fn a_gestures_sets_undo_as_one_edit() {
    let (mut api, session) = started("Api Gestures");
    let mut cx = Context::seeded(3);
    let hero = cx.world_mut().spawn(Transform::IDENTITY);
    let foe = cx.world_mut().spawn(Transform::IDENTITY);
    let [hero_id, foe_id] = [hero, foe].map(|e| cx.world().id(e).expect("alive").to_string());
    let mut stepper = Stepper::default();
    stepper.pause();
    let client = move |mut client: Client| {
        let set = |id: &str, path: &str, x: i32| json!({"set": {"id": id, "component": "Transform", "path": path, "value": x}});
        for x in [1, 2, 3] {
            let apply = json!({"operations": [set(&hero_id, "translation.x", x)], "gesture": 9});
            client.call_as::<Applied>("apply", apply).expect("set");
        }
        let history: History = client.call_as("edits", ()).expect("the edits");
        let undone: Option<gg_api::Edit> = client.call_as("undo", ()).expect("undone");
        // Two entities' sets, then another field's, twice, as one gesture.
        for x in [4, 5] {
            let sets = [
                set(&hero_id, "translation.x", x),
                set(&foe_id, "translation.x", x),
            ];
            for sets in [&sets[..], &[set(&foe_id, "scale.y", x)]] {
                let apply = json!({"operations": sets, "gesture": 10});
                client.call_as::<Applied>("apply", apply).expect("sets");
            }
        }
        let both: History = client.call_as("edits", ()).expect("the edits");
        let undone_both: Option<gg_api::Edit> = client.call_as("undo", ()).expect("undone");
        let refuse = |client: &mut Client, operations: Value| {
            let apply = json!({"operations": operations, "gesture": 11});
            client.call("apply", apply).expect_err("refused").code
        };
        let same = refuse(
            &mut client,
            json!([
                set(&hero_id, "translation.x", 6),
                set(&hero_id, "translation.x", 7)
            ]),
        );
        let fields = refuse(
            &mut client,
            json!([
                set(&hero_id, "translation.x", 6),
                set(&foe_id, "translation.y", 7)
            ]),
        );
        let none = refuse(&mut client, json!([]));
        let after: History = client.call_as("edits", ()).expect("the edits");
        (
            (history, undone),
            (both, undone_both),
            [same, fields, none],
            after,
        )
    };
    let (one, two, refused, after) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(one.0.authors[0].done.len(), 1, "one edit: {:?}", one.0);
    assert!(one.1.is_some());
    assert_eq!(two.0.authors[0].done.len(), 1, "one edit: {:?}", two.0);
    assert!(two.1.is_some());
    assert_eq!(refused, ["api.bad_params"; 3]);
    assert_eq!(
        after.authors[0].done.len(),
        0,
        "the refused changed nothing"
    );
    let at = |e| cx.world().get::<Transform>(e).copied();
    let start = Some(Transform::IDENTITY);
    assert_eq!(
        [at(hero), at(foe)],
        [start; 2],
        "both gestures undone whole"
    );
}

/// An edit naming a texture no layer loaded has the texture loaded before the edit's read.
///
/// The texture loads from its file under the root. An edit whose texture can't load is refused
/// with why.
#[test]
fn an_edit_loads_the_textures_it_names() {
    let (mut api, session) = started("Api Textures");
    let dir = Scratch::new("api-textures");
    fs::create_dir_all(dir.0.join("assets")).expect("a directory");
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    fs::write(dir.0.join("assets/stone.png"), png).expect("a PNG");
    let id = "5f3c9a1e07b2d846";
    let meta = gg_api::asset::Meta::new(id.parse().expect("an ID"));
    fs::write(dir.0.join("assets/stone.png.meta"), meta.text()).expect("its ID file");
    let mut cx = Context::seeded(3).root(dir.0.clone());
    let hero = cx
        .world_mut()
        .spawn((Transform::IDENTITY, Sprite::default()));
    let hero_id = cx.world().id(hero).expect("alive").to_string();
    let mut stepper = Stepper::default();
    stepper.pause();
    let client = move |mut client: Client| {
        let set = |texture: &str| {
            let set =
                json!({"id": hero_id, "component": "Sprite", "path": "texture", "value": texture});
            json!({"operations": [{"set": set}]})
        };
        let applied = client.call_as::<Applied>("apply", set(id));
        let refused = client.call("apply", set("assets/none.png"));
        (applied, refused.expect_err("no file"))
    };
    let (applied, refused) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    applied.expect("set");
    assert_eq!(refused.code, "api.no_texture", "{}", refused.message);
    assert!(
        refused.message.contains("asset.bad_texture"),
        "{}",
        refused.message
    );
    let sprite = cx.world().get::<Sprite>(hero).expect("a sprite");
    let texture = sprite.texture.expect("a texture");
    assert_eq!(cx.world().assets().path(texture), Some("assets/stone.png"));
}

/// An edit naming a built-in shape has the shape made before the edit's read, like a file's model
/// is loaded.
///
/// A created root spawns its node. A `gg:` name that's no shape's is refused with why.
#[test]
fn an_edit_makes_the_shapes_it_names() {
    let (mut api, session) = started("Api Shapes");
    let mut cx = Context::seeded(3);
    let mut stepper = Stepper::default();
    stepper.pause();
    let client = move |mut client: Client| {
        let create = |model: &str| {
            let components = json!({"Transform": {}, "ModelRoot": {"0": model}});
            json!({"operations": [{"create": {"components": components}}]})
        };
        let applied = client.call_as::<Applied>("apply", create("gg:capsule"));
        let refused = client.call("apply", create("gg:cone"));
        (applied, refused.expect_err("no such shape"))
    };
    let (applied, refused) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    let applied = applied.expect("created");
    assert_eq!(refused.code, "api.no_model", "{}", refused.message);
    assert!(
        refused.message.contains("asset.unknown_shape"),
        "{}",
        refused.message
    );
    let world = cx.world();
    let id = applied.entities[0].parse::<EntityId>().expect("an ID");
    let root = world.entity(id).expect("created");
    let capsule = world.assets().model("gg:capsule").expect("made");
    assert_eq!(
        world.get::<crate::ModelRoot>(root),
        Some(&crate::ModelRoot(capsule))
    );
    let node = world.children(root).expect("alive").next().expect("a node");
    let drawn = world.get::<crate::MeshDraw>(node);
    assert!(drawn.is_some(), "drawing");
}

/// What [`clients_apply_edits_and_each_undoes_its_own`]'s clients get.
struct Edited {
    set: Applied,
    created: Applied,
    refused: [Failure; 3],
    others: Option<gg_api::Edit>,
    history: History,
    undone: Option<gg_api::Edit>,
    redone: Option<gg_api::Edit>,
    undone_for_them: Option<gg_api::Edit>,
    nothing: Option<gg_api::Edit>,
}

/// Edits apply while paused, each all or nothing.
///
/// Each client undoes only its own edits, except those of an author it names. Undo and redo step
/// through an edit's operations together.
#[test]
fn clients_apply_edits_and_each_undoes_its_own() {
    let (mut api, session) = started("Api Edits");
    let mut cx = Context::seeded(2);
    let hero = cx
        .world_mut()
        .spawn((Transform::IDENTITY, Name("Hero".to_owned())));
    let hero_id = cx.world().id(hero).expect("alive").to_string();
    let mut stepper = Stepper::default();
    stepper.pause();
    let other = session.clone();
    let asked = hero_id.clone();
    let client = move |mut client: Client| {
        let hero = asked;
        let apply = |client: &mut Client, operations: Value| {
            client.call_as::<Applied>("apply", json!({ "operations": operations }))
        };
        let set = json!([
            {"set": {"id": hero, "component": "Transform", "path": "translation.x", "value": 2}},
            {"set": {"id": hero, "component": "Name", "path": "0", "value": "Ace"}},
        ]);
        let set = apply(&mut client, set).expect("set");
        // Missing fields take their defaults; the parent is the hero.
        let create = json!([{"create": {"parent": hero, "components": {
            "Transform": {"scale": [2, 2, 2]},
            "Name": {"0": "Kid"},
        }}}]);
        let created = apply(&mut client, create).expect("created");
        let refused = [
            // The second's refusal undoes the first.
            json!([
                {"set": {"id": hero, "component": "Transform", "path": "translation.y", "value": 5}},
                {"delete": {"id": "0000000000000001"}},
            ]),
            json!([{"set": {"id": hero, "component": "Transform", "path": "translation", "value": 1}}]),
            json!([{"add": {"id": hero, "component": "Nope"}}]),
        ]
        .map(|operations| apply(&mut client, operations).expect_err("refused"));
        let mut them = Client::connect(&other, "other", DEADLINE).expect("it connects");
        let others = them.call_as("undo", ()).expect("nothing of theirs");
        let history = client.call_as("edits", ()).expect("the edits");
        let undone = client.call_as("undo", ()).expect("the create undone");
        let redone = client.call_as("redo", ()).expect("redone");
        let undone_for_them = them
            .call_as("undo", json!({"author": "test"}))
            .expect("the create undone for test");
        client
            .call_as::<Option<gg_api::Edit>>("undo", ())
            .expect("the set undone");
        let nothing = client.call_as("undo", ()).expect("nothing left");
        Edited {
            set,
            created,
            refused,
            others,
            history,
            undone,
            redone,
            undone_for_them,
            nothing,
        }
    };
    let edited = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(edited.set.entities, Vec::<String>::new());
    assert_eq!(edited.created.entities.len(), 1);
    let kid = &edited.created.entities[0];
    let codes = edited.refused.map(|failure| failure.code);
    assert_eq!(
        codes,
        [
            "ecs.no_entity",
            "reflect.wrong_kind",
            "reflect.unknown_type"
        ]
    );
    assert_eq!(edited.others, None);
    let words = |words: &[&str]| {
        words
            .iter()
            .map(|&word| word.to_owned())
            .collect::<Vec<_>>()
    };
    let expected = Authored {
        author: "test".to_owned(),
        done: vec![
            words(&[
                &format!("set `Transform.translation.x` of {hero_id}"),
                &format!("set `Name.0` of {hero_id}"),
            ]),
            words(&[&format!("create {kid}")]),
        ],
        undone: Vec::new(),
        done_more: 0,
        undone_more: 0,
    };
    assert_eq!(edited.history.authors, [expected]);
    let create = gg_api::Edit {
        author: "test".to_owned(),
        operations: words(&[&format!("create {kid}")]),
        kept_in: None,
        not_kept: None,
        changed: Vec::new(),
    };
    assert_eq!(edited.undone.as_ref(), Some(&create));
    assert_eq!(edited.redone.as_ref(), Some(&create));
    assert_eq!(edited.undone_for_them.as_ref(), Some(&create));
    assert_eq!(edited.nothing, None);
    // Every edit undone; the refused ones never applied.
    let world = cx.world();
    assert_eq!(world.entities(None).expect("all").len(), 1);
    assert_eq!(world.get::<Transform>(hero), Some(&Transform::IDENTITY));
    assert_eq!(
        world.get::<Name>(hero).map(|name| name.0.as_str()),
        Some("Hero")
    );
    assert_eq!(stepper.ticks, 0, "paused, edits apply all the same");
}

/// `quit` is answered, and ends the run once the frame's served.
#[test]
fn quit_is_answered_and_ends_the_run() {
    let (mut api, session) = started("Api Quit");
    let mut cx = Context::seeded(3);
    let mut stepper = Stepper::default();
    let client = thread::spawn(move || {
        let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
        client
            .call("quit", Value::Null)
            .map(|result| result.get().to_owned())
    });
    let start = Instant::now();
    while !api.serve(&mut cx, &mut Stack::default(), &mut stepper) {
        assert!(start.elapsed() < DEADLINE, "no quit came");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(client.join().expect("no panic").as_deref(), Ok("{}"));
}

/// `snapshot` writes the whole world from its own thread, answering path, ticks, entities and
/// bytes.
///
/// A run restores from the snapshot. A relative path or a snapshot before the first tick is
/// refused.
#[test]
fn a_snapshot_is_written_where_its_asked() {
    let (mut api, session) = started("Api Snapshots");
    let mut cx = Context::seeded(5);
    for _ in 0..3 {
        cx.world_mut()
            .spawn((Transform::IDENTITY, Sprite::default()));
    }
    // Paused, so no tick runs before the client asks.
    let mut stepper = Stepper::default();
    stepper.pause();
    let dir = Scratch::new("api-snapshot");
    fs::create_dir_all(&dir.0).expect("a directory");
    let path = dir.0.join("world.snapshot");
    let asked = path.clone();
    let client = move |mut client: Client| {
        let mut refused = Vec::new();
        for path in [json!("world.snapshot"), json!(asked)] {
            let call = client.call("snapshot", json!({ "path": path }));
            refused.push(call.expect_err("refused").code);
        }
        client.call("step", json!({"ticks": 1})).expect("stepped");
        let taken: Snapshotted =
            (client.call_as("snapshot", json!({"path": asked}))).expect("a snapshot");
        (refused, taken)
    };
    let (refused, taken) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(refused, ["api.bad_params", "api.not_ticked"]);
    assert_eq!((&taken.path, taken.ticks, taken.entities), (&path, 1, 3));
    assert_eq!(taken.bytes, fs::metadata(&path).expect("written").len());
    let snapshot = crate::snapshot::Snapshot::read(&path, "Api Snapshots").expect("read");
    let mut restored = Context::seeded(6);
    let ticks = snapshot
        .restore(restored.world_mut(), &[])
        .expect("restored");
    assert_eq!(ticks, taken.ticks);
    assert_eq!(restored.world().hash(), cx.world().hash());
}

/// A preparing connection holds back another author's edit until the supervisor decides.
/// Disconnect releases the edit. A commit ends the run without accepting it.
#[test]
fn a_prepared_snapshot_holds_the_frame_until_commit_or_disconnect() {
    let (mut api, session) = started("Api Prepared Snapshot");
    let (passed, wakes) = mpsc::channel();
    api.set_waker(Box::new(move || {
        let _ = passed.send(());
    }));
    let mut cx = Context::seeded(21);
    let hero = cx.world_mut().spawn(Transform::IDENTITY);
    let id = cx.world().id(hero).expect("alive").to_string();
    let mut stepper = Stepper::default();
    stepper.step(Tick::DT, |_| true, || Duration::ZERO);
    let dir = Scratch::new("api-prepared");
    fs::create_dir_all(&dir.0).unwrap();
    let path = dir.0.join("world.snapshot");
    let prepare = json!({"path": path, "prepare": true});
    let grant = Some(vec!["files".to_owned(), "snapshot".to_owned()]);
    let mut limited = Client::connect_granted(&session, "editor", grant, DEADLINE).unwrap();
    let refused = limited.call("snapshot", prepare.clone()).unwrap_err();
    assert_eq!(refused.code, "api.ungranted");
    let mut client = Client::connect(&session, "supervisor", DEADLINE).unwrap();
    let keyed = client.call_keyed("snapshot", prepare.clone(), Some("old"));
    assert_eq!(keyed.unwrap_err().code, "api.bad_params");
    for (commit, x) in [(false, 3.0), (true, 5.0)] {
        let mut supervisor = Client::connect(&session, "supervisor", DEADLINE).unwrap();
        let params = prepare.clone();
        let decision = thread::spawn(move || {
            let taken: Snapshotted = supervisor.call_as("snapshot", params).unwrap();
            if commit {
                supervisor.call("quit", Value::Null).unwrap();
            }
            taken
        });
        wakes.recv_timeout(DEADLINE).unwrap();
        let mut author = Client::connect(&session, "artist", DEADLINE).unwrap();
        let set = json!({"set": {"id": id, "component": "Transform", "path": "translation.x", "value": x}});
        let edit = thread::spawn(move || author.call("apply", json!({"operations": [set]})));
        wakes.recv_timeout(DEADLINE).unwrap();
        assert_eq!(
            api.serve(&mut cx, &mut Stack::default(), &mut stepper),
            commit
        );
        assert_eq!(decision.join().unwrap().path, path);
        let applied = edit.join().unwrap();
        if commit {
            assert_eq!(applied.unwrap_err().code, "api.quitting");
        } else {
            applied.expect("the canceled restart lets the edit through");
        }
        assert_eq!(
            cx.world().get::<Transform>(hero).unwrap().translation.x,
            3.0
        );
    }
}

/// A final snapshot says whether the scenes hold authors' unsaved edits. What the game's ticks did
/// to the open scene in a run without a world as edited isn't one.
#[test]
fn a_final_snapshot_counts_only_edits_as_unsaved() {
    let (mut api, session) = started("Api Final Snapshot");
    let dir = Scratch::new("api-final-snapshot");
    let (_, ids) = scenes::project(&dir.0, 2);
    let mut cx = scenes::started(&dir.0);
    let moved = cx.world().entity(ids[0]).expect("alive");
    let to = Transform::from_translation(DVec3::X);
    cx.world_mut().insert(moved, to).expect("alive");
    let path = dir.0.join("final.snapshot");
    let edited = ids[1].to_string();
    let last = session.clone();
    let client = move |mut client: Client| {
        let unsaved = || {
            let mut supervisor = Client::connect(&last, "supervisor", DEADLINE).expect("connects");
            let prepare = json!({"path": path, "prepare": true});
            let taken: Snapshotted = supervisor.call_as("snapshot", prepare).expect("taken");
            taken.unsaved
        };
        let ticked = unsaved();
        let status: Status = client.call_as("status", ()).expect("a status");
        let set = json!({"set": {"id": edited, "component": "Transform",
            "path": "translation.x", "value": 2.0}});
        client
            .call("apply", json!({"operations": [set]}))
            .expect("set");
        (ticked, status.unsaved, unsaved())
    };
    let mut stepper = Stepper::default();
    stepper.step(Tick::DT, |_| true, || Duration::ZERO);
    let unsaved = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(unsaved, (Some(false), true, Some(true)));
}

/// A `snapshot` with `quit` is written and answered before the frame ends the run.
///
/// What follows it in that frame is refused, applying nothing, so a restart loses no answered edit.
/// It takes the pause again.
#[test]
fn a_snapshot_that_quits_is_written_first_and_nothing_after_it_applies() {
    let (mut api, session) = started("Api Snapshot Quits");
    let (passed, wakes) = mpsc::channel();
    api.set_waker(Box::new(move || {
        let _ = passed.send(());
    }));
    let mut cx = Context::seeded(21);
    let hero = cx.world_mut().spawn(Transform::IDENTITY);
    let hero = cx.world().id(hero).expect("alive").to_string();
    let mut stepper = Stepper::default();
    stepper.step(Tick::DT, |_| true, || Duration::ZERO);
    stepper.pause();
    let dir = Scratch::new("api-snapshot-quits");
    fs::create_dir_all(&dir.0).expect("a directory");
    let path = dir.0.join("world.snapshot");
    let (mut stream, mut answers) = said_hello(&session);
    let set = json!({"set": {"id": hero, "component": "Transform", "path": "translation.x",
                             "value": 5.0}});
    for request in [
        json!({"id": 1, "method": "snapshot", "params": {"path": path, "quit": true}}),
        json!({"id": 2, "method": "apply", "params": {"operations": [set]}}),
    ] {
        stream
            .write_all(format!("{request}\n").as_bytes())
            .expect("written");
        wakes.recv_timeout(DEADLINE).expect("passed on");
    }
    let hash = cx.world().hash();
    let quits = api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    let [taken, refused] = [1, 2].map(|_| {
        let line = gg_api::read_line(&mut answers).expect("an answer");
        serde_json::from_str::<Value>(&line.expect("a line")).expect("JSON")
    });
    assert!(quits, "the run ends");
    assert_eq!(taken["result"]["path"], json!(path));
    assert_eq!(refused["error"]["code"], "api.quitting");
    assert_eq!(cx.world().hash(), hash, "nothing applied after it");
    let snapshot = crate::snapshot::Snapshot::read(&path, "Api Snapshot Quits");
    let snapshot = snapshot.expect("written before the run ended");
    assert!(snapshot.paused);
    let (mut restored, mut again) = (Stepper::default(), Context::new(None));
    let mut stack = Stack::default();
    crate::main_loop::start(
        &mut stack,
        &mut again,
        &mut restored,
        Some(snapshot),
        false,
        false,
        true,
    )
    .expect("restored");
    assert!(restored.paused() && !restored.stopped());
    assert_eq!(restored.ticks, 1);
    // Restored paused, the run runs no tick yet is snapshotted, because it attached nothing its
    // first tick would apply.
    drop(api);
    let (mut api, session) = started("Api Snapshot Quits Again");
    let again_path = dir.0.join("again.snapshot");
    let asked = again_path.clone();
    let taken = serving(
        &mut api,
        &mut again,
        &mut stack,
        &mut restored,
        session,
        move |mut client| client.call_as::<Snapshotted>("snapshot", json!({"path": asked})),
        |_, _, _| {},
    );
    let taken = taken.expect("a snapshot of the run restored paused");
    assert_eq!((&taken.path, taken.ticks), (&again_path, 1));
    assert_eq!(restored.ran(), 0, "no tick ran");
}

/// The run's first frame, before any layer's update, answers nothing, though `ping` counts it.
///
/// A request that came as the run started is answered as the second frame starts, with what the
/// first update made. A restarted game's HUD is answered as its restored world has it, not as its
/// file does.
#[test]
fn the_runs_first_frame_answers_nothing_and_the_second_reads_its_update() {
    let (api, session) = started("Api First Frame");
    let mut api = Some(api);
    let (passed, wakes) = mpsc::channel();
    crate::api::set_waker(&mut api, move || {
        let _ = passed.send(());
    });
    let (mut cx, mut stack, mut stepper) =
        (Context::seeded(22), Stack::default(), Stepper::default());
    let (mut stream, mut answers) = said_hello(&session);
    let mut ask = |request: Value| {
        let line = format!("{request}\n");
        stream.write_all(line.as_bytes()).expect("written");
    };
    ask(json!({"id": 1, "method": "status"}));
    wakes.recv_timeout(DEADLINE).expect("passed on");
    assert!(!crate::api::serve(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper
    ));
    ask(json!({"id": 2, "method": "ping"}));
    let mut answer = || {
        let line = gg_api::read_line(&mut answers).expect("an answer");
        serde_json::from_str::<Value>(&line.expect("a line")).expect("JSON")
    };
    let pulse = answer();
    assert_eq!(
        (&pulse["id"], &pulse["result"]["frames"]),
        (&json!(2), &json!(1))
    );
    // As the first frame's update would.
    cx.world_mut().spawn(Transform::IDENTITY);
    assert!(!crate::api::serve(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper
    ));
    let status = answer();
    assert_eq!(status["id"], 1, "the status asked before the first frame");
    assert_eq!(status["result"]["entities"], 1, "{status}");
    assert_eq!(status["result"]["frames"], 2);
}

/// What [`stop_brings_back_the_world_as_edited_that_play_copied`]'s client gets.
struct Stopped {
    stopped: Status,
    still: Status,
    snapshot: Snapshotted,
    refused: String,
    refused_alone: String,
    edited: Hash,
    played: Status,
    copied: Snapshotted,
    ticking: Status,
    failed: String,
    gestured: String,
    back: Status,
    back_x: Value,
    hash: Hash,
    history: History,
    undone: Option<gg_api::Edit>,
}

/// `stop` halts the game, and `play` runs a copy of the world as edited.
///
/// - `stop` halts ticks (paused or not), refuses `step` and an edit of only the copy, and allows a
///   snapshot.
/// - `play` runs a copy of the world as edited. A snapshot may take the copy before its first
///   tick. A client's edits pass through to the copy, except those of only the copy (`play`,
///   which takes no gesture).
/// - The next `stop` fails waiting `step`s, leaves the game paused and restores the world as
///   edited. It keeps the same ticks, with both edits passed, which `undo` takes back.
///
/// Every answer says whether the game is stopped.
#[test]
fn stop_brings_back_the_world_as_edited_that_play_copied() {
    let (mut api, session) = started("Api Play And Stop");
    let mut cx = Context::seeded(8);
    let hero = cx.world_mut().spawn(Transform::IDENTITY);
    let hero_id = cx.world().id(hero).expect("alive").to_string();
    // Paused, so no tick runs before the client asks.
    let mut stepper = Stepper::default();
    stepper.pause();
    let dir = Scratch::new("api-stop");
    fs::create_dir_all(&dir.0).expect("a directory");
    let path = dir.0.join("stopped.snapshot");
    let (asked, other) = (path.clone(), session.clone());
    let copy = dir.0.join("copy.snapshot");
    let client = move |mut client: Client| {
        let set = |x: i32| {
            let path = "translation.x";
            let set = json!({"id": hero_id, "component": "Transform", "path": path, "value": x});
            json!({"operations": [{ "set": set }]})
        };
        let status = |client: &mut Client| client.call_as::<Status>("status", ());
        let stopped: Status = client.call_as("stop", ()).expect("stopped");
        // Stopped, it runs no ticks, paused or not.
        client.call_as::<Status>("resume", ()).expect("resumed");
        let still = loop {
            let status = status(&mut client).expect("a status");
            if status.frames > stopped.frames + 2 {
                break status;
            }
        };
        let snapshot = (client.call_as("snapshot", json!({ "path": asked })))
            .expect("a snapshot before any tick");
        let step = client.call("step", json!({"ticks": 1}));
        let refused = step.expect_err("refused").code;
        let alone = |x: i32| {
            let mut alone = set(x);
            alone["play"] = json!(true);
            alone
        };
        let refused_alone = client.call("apply", alone(1)).expect_err("refused").code;
        client.call_as::<Applied>("apply", set(1)).expect("set");
        let edited = client.call_as("hash", ()).expect("a hash");
        // Played paused: a copy of a world whose layers' queues `stop` emptied.
        client.call_as::<Status>("pause", ()).expect("paused");
        let played: Status = client.call_as("play", ()).expect("played");
        let copied = (client.call_as("snapshot", json!({ "path": copy })))
            .expect("a snapshot before the copy's first tick");
        client.call_as::<Status>("resume", ()).expect("resumed");
        let ticking = loop {
            let status = status(&mut client).expect("a status");
            if status.ticks > played.ticks {
                break status;
            }
        };
        client
            .call_as::<Applied>("apply", set(2))
            .expect("set in the copy");
        client
            .call_as::<Applied>("apply", alone(5))
            .expect("set in the copy alone");
        let mut gestured = alone(6);
        gestured["gesture"] = json!(7);
        let gestured = client.call("apply", gestured).expect_err("refused").code;
        // Another client's step, waiting for its ticks, which pauses the game.
        let stepping = thread::spawn(move || {
            let mut them = Client::connect(&other, "other", DEADLINE).expect("it connects");
            let step = them.call("step", json!({"ticks": MOST_STEPS}));
            step.expect_err("failed").code
        });
        while !status(&mut client).expect("a status").paused {}
        let back: Status = client.call_as("stop", ()).expect("stopped");
        Stopped {
            stopped,
            still,
            snapshot,
            refused,
            refused_alone,
            edited,
            played,
            copied,
            ticking,
            failed: stepping.join().expect("the step didn't panic"),
            gestured,
            back,
            back_x: (client.call_as(
                "get",
                json!({"id": hero_id, "component": "Transform", "path": "translation.x"}),
            ))
            .expect("got"),
            hash: client.call_as("hash", ()).expect("a hash"),
            history: client.call_as("edits", ()).expect("the edits"),
            undone: client.call_as("undo", ()).expect("undone"),
        }
    };
    let got = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert!(got.stopped.stopped && got.still.stopped && !got.still.paused);
    assert_eq!((got.stopped.ticks, got.still.ticks), (0, 0));
    assert_eq!(
        (got.snapshot.ticks, got.refused.as_str()),
        (0, "api.stopped")
    );
    assert_eq!(got.refused_alone, "api.stopped");
    assert_eq!(got.gestured, "api.bad_params");
    assert_eq!(got.back_x, json!(2.0), "without the copy's own edit");
    let snapshot = crate::snapshot::Snapshot::read(&path, "Api Play And Stop");
    assert!(snapshot.expect("read").stopped, "it says it's stopped");
    assert!(!got.played.stopped && !got.ticking.stopped);
    assert_eq!(got.copied.ticks, got.played.ticks);
    assert_eq!(got.failed, "api.stopped");
    assert!(got.back.stopped && got.back.paused);
    assert_eq!(got.back.ticks, got.played.ticks, "the world as edited's");
    assert_ne!(got.hash, got.edited, "the copy's edit passed through");
    let [authored] = &got.history.authors[..] else {
        panic!("one author: {:?}", got.history);
    };
    assert_eq!(
        authored.done.len(),
        2,
        "the edit before `play`, and the copy's"
    );
    assert!(got.undone.is_some());
    let x = cx.world().get::<Transform>(hero).map(|at| at.translation.x);
    assert_eq!(x, Some(1.0), "the copy's edit undone");
    assert!(cx.dev.edited.is_none());
}

/// `explain` follows the live ID across a rename and distinguishes both worlds from the file.
#[test]
fn a_client_explains_a_field_in_play_and_in_the_scene() {
    let (mut api, session) = started("Api Explain");
    let dir = Scratch::new("api-explain");
    scenes::project(&dir.0, 0);
    let text = r#"(entities: {
        "0000000000000001": (Name: ("Hero"), PlatformerMotor: (jump_speed: 99)),
        "0000000000000002": (Name: ("Other"), PlatformerMotor: (/* jump_speed: 33 */
            jump_speed: 11), Sprite: ()),
    })"#;
    scenes::save(&dir.0.join("scenes/main.ron"), text, 0);
    let mut cx = scenes::started(&dir.0);
    let usage = gg_api::FieldUse {
        action: "Jump".into(),
        units: "world units/s".into(),
        consumer: "motor".into(),
        test: "jump".into(),
    };
    cx.describe_field("PlatformerMotor", "jump_speed", usage.clone())
        .expect("known field");
    let mut stack = Stack::default();
    let [hero, other] = ["0000000000000001", "0000000000000002"].map(|id| {
        let id = id.parse().expect("an ID");
        cx.world().entity(id).expect("in the scene")
    });
    let set = |cx: &mut Context, speed| {
        let motor = cx.world_mut().get_mut::<crate::PlatformerMotor>(other);
        motor.expect("a motor").jump_speed = speed;
    };
    set(&mut cx, 12.0);
    stack.play(&mut cx, 0);
    cx.world_mut().get_mut::<Name>(hero).expect("named").0 = "Other".into();
    cx.world_mut().get_mut::<Name>(other).expect("named").0 = "Hero".into();
    set(&mut cx, 14.0);
    let mut stepper = Stepper::default();
    stepper.pause();
    let client = |mut client: Client| {
        let mut explain = |component: &str| {
            let params = json!({"id": "Hero", "component": component});
            client
                .call_as::<gg_api::Explanation>("explain", params)
                .expect("a field")
        };
        (
            explain("PlatformerMotor.jump_speed"),
            explain("Sprite.texture"),
        )
    };
    let (speed, texture) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(speed.id, "0000000000000002");
    assert!(speed.copy);
    assert_eq!(speed.live, json!(14.0));
    assert_eq!(speed.authored, Some(json!(12.0)));
    assert_eq!(speed.default, Some(json!(13.5)));
    assert_eq!(speed.declared, Some(usage));
    let source = speed.scene.expect("explicit in the open scene");
    assert_eq!(source.path, "scenes/main.ron");
    assert_eq!(source.line, 4);
    assert_eq!(source.value, json!(11.0));
    assert_eq!(texture.authored, Some(Value::Null));
    assert_eq!(texture.default, Some(Value::Null));
    assert_eq!(texture.scene, None);
}

/// A client saves the open scene, saves it elsewhere, opens one in its place and empties it.
///
/// After the save, the watch's next look applies nothing. Opening discards unsaved edits once
/// refused, and loads named textures. Each answers with the status: open scene, unsaved or not.
/// What can't be done gets a code.
#[test]
fn a_client_saves_opens_and_empties_the_open_scene() {
    let logged = crate::testing::logged();
    let (mut api, session) = started("Api Scenes");
    let dir = Scratch::new("api-scenes");
    let (_, ids) = scenes::project(&dir.0, 1);
    let scenes_dir = dir.0.join("scenes");
    fs::create_dir_all(dir.0.join("assets")).expect("a directory");
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    fs::write(dir.0.join("assets/stone.png"), png).expect("a PNG");
    // A sprite of a texture no layer adds; opening it loads it.
    let level2 =
        "(entities: {\"00000000000a5001\": (Sprite: (texture: Some(\"assets/stone.png\")))})\n";
    scenes::save(&scenes_dir.join("level2.ron"), level2, 0);
    fs::write(dir.0.join("outside.ron"), "(entities: {})\n").expect("written");
    let mut cx = scenes::started(&dir.0);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    stepper.pause();
    let scene = |client: &mut Client, params: Value| client.call_as::<Status>("scene", params);
    let create = json!({"operations": [{"create": {"components": {"Transform": {}}}}]});
    let client = move |mut client: Client| {
        let loaded = client.call_as("status", ()).expect("a status");
        client.call_as::<Applied>("apply", create).expect("created");
        let edited = client.call_as("status", ()).expect("a status");
        let saved = scene(&mut client, json!({"action": "save"})).expect("saved");
        (loaded, edited, saved)
    };
    let (loaded, edited, saved): (Status, Status, Status) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session.clone(),
        client,
        |_, _, _| {},
    );
    scenes::look_now(&mut cx, &mut stack);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert!(
        !codes.iter().any(|code| code == "scene.applied"),
        "{codes:?}"
    );
    let logs = cx
        .scene
        .authors
        .logs(cx.world())
        .map(|(author, _)| author.to_owned());
    assert_eq!(logs.collect::<Vec<_>>(), ["test"], "no edit of the file's");
    let id = ids[0].to_string();
    let set = json!({"operations": [{"set": {"id": id, "component": "Transform",
        "path": "translation.x", "value": 2}}]});
    let client = move |mut client: Client| {
        let saved_as = (scene(
            &mut client,
            json!({"action": "save", "path": "scenes/copy.ron"}),
        ))
        .expect("saved as");
        let open = json!({"action": "open", "path": "scenes/level2.ron"});
        client.call_as::<Applied>("apply", set).expect("set");
        let unsaved = scene(&mut client, open.clone()).expect_err("unsaved").code;
        let mut discarded = open;
        discarded["discard"] = json!(true);
        let opened = scene(&mut client, discarded).expect("opened");
        let emptied = scene(&mut client, json!({"action": "new"})).expect("emptied");
        let refused = [
            json!({"action": "save"}),
            json!({"action": "open", "path": "outside.ron"}),
            json!({"action": "open", "path": "scenes/none.ron"}),
        ];
        let refused = refused.map(|params| scene(&mut client, params).expect_err("refused").code);
        (saved_as, unsaved, opened, emptied, refused.to_vec())
    };
    let (saved_as, unsaved, opened, emptied, refused) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    let named = |status: &Status| (status.scene.clone(), status.unsaved);
    let title = |name: &str| Some(name.to_owned());
    assert_eq!(named(&loaded), (title("scenes/main.ron"), false));
    assert_eq!(named(&edited), (title("scenes/main.ron"), true));
    assert_eq!(named(&saved), (title("scenes/main.ron"), false));
    assert_eq!(named(&saved_as), (title("scenes/copy.ron"), false));
    assert_eq!(unsaved, "scene.unsaved");
    assert_eq!(named(&opened), (title("scenes/level2.ron"), false));
    assert!(cx.world().assets().texture("assets/stone.png").is_some());
    assert_eq!((named(&emptied), emptied.entities), ((None, false), 0));
    assert_eq!(refused, ["scene.untitled", "scene.bad_path", "scene.file"]);
    assert!(scenes_dir.join("copy.ron").is_file());
}

/// A client's edits of a level that the playing game went on to are kept as the level's.
///
/// Every answer says so: the edit's, a guarded one's, an undo's, `explain`'s, and the status's as
/// the game plays, once it stops, and once the level is saved and opened. A snapshot's `unsaved`
/// line says whether they're saved.
#[test]
fn a_client_edits_the_level_a_game_went_on_to() {
    let (mut api, session) = started("Api Level");
    let dir = Scratch::new("api-level");
    scenes::project(&dir.0, 1);
    let level = "(entities: {\"00000000000a5001\": (Transform: ())})\n";
    let file = dir.0.join("scenes/level.ron");
    scenes::save(&file, level, 0);
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    fs::write(dir.0.join("stone.png"), png).expect("a PNG");
    let mut cx = scenes::started(&dir.0);
    let mut stack = Stack::default();
    stack.play(&mut cx, 0);
    // As its ticks do.
    cx.world_mut().change_scene("scenes/level.ron");
    cx.change_asked_scene();
    cx.confirm_scene();
    let snapshot = dir.0.join("level.snapshot");
    let holds_edits = move |client: &mut Client| {
        let taken = client.call("snapshot", json!({"path": snapshot}));
        taken.expect("a snapshot");
        let file = fs::read(&snapshot).expect("read");
        let line = file.split(|&byte| byte == b'\n').nth(6).expect("a line");
        String::from_utf8(line.to_owned()).expect("UTF-8")
    };
    let client = move |mut client: Client| {
        let level = Some("scenes/level.ron".to_owned());
        let playing: Status = client.call_as("status", ()).expect("a status");
        assert_eq!(
            (&playing.playing_scene, playing.also_unsaved.len()),
            (&level, 0)
        );
        let set = |x: f64, expect: Option<Value>| {
            let mut asked = json!({"operations": [{"set": {"id": "00000000000a5001",
                "component": "Transform", "path": "translation.x", "value": x}}]});
            if let Some(expect) = expect {
                asked["expect"] = expect;
            }
            asked
        };
        let applied: Applied = client.call_as("apply", set(4.0, None)).expect("set");
        assert_eq!((&applied.kept_in, &applied.not_kept), (&level, &None));
        let expect = json!({"value": 4.0, "authored": 4.0});
        let applied: Applied = client
            .call_as("apply", set(5.0, Some(expect)))
            .expect("set");
        assert_eq!(applied.kept_in, level);
        let undone: Option<gg_api::Edit> = client.call_as("undo", ()).expect("undone");
        let undone = undone.expect("an edit");
        assert_eq!((undone.kept_in, undone.not_kept), (level.clone(), None));
        client
            .call_as::<Option<gg_api::Edit>>("redo", ())
            .expect("redone");
        // A texture that no scene names loads for both.
        let sprite = json!({"operations": [{"add": {"id": "00000000000a5001",
            "component": "Sprite", "value": {"texture": "stone.png"}}}]});
        let applied: Applied = client.call_as("apply", sprite).expect("added");
        assert_eq!((&applied.kept_in, &applied.not_kept), (&level, &None));
        // Neither an edit of only the copy nor its undo is kept.
        let mut alone = set(9.0, None);
        alone["play"] = json!(true);
        let applied: Applied = client.call_as("apply", alone).expect("set");
        assert_eq!((applied.kept_in, applied.not_kept), (None, None));
        let undone: Option<gg_api::Edit> = client.call_as("undo", ()).expect("undone");
        assert_eq!(undone.expect("an edit").kept_in, None);
        let field = json!({"id": "00000000000a5001", "component": "Transform",
            "path": "translation.x"});
        let told: gg_api::Explanation = client.call_as("explain", field).expect("explained");
        assert_eq!((told.live, told.authored), (json!(5.0), Some(json!(5.0))));

        let main = Some("scenes/main.ron".to_owned());
        let stopped: Status = client.call_as("stop", ()).expect("stopped");
        assert_eq!(
            (&stopped.scene, stopped.unsaved, &stopped.playing_scene),
            (&main, false, &None)
        );
        assert_eq!(stopped.also_unsaved, ["scenes/level.ron"]);
        assert_eq!(holds_edits(&mut client), "unsaved true");
        let saved: Status = client
            .call_as("scene", json!({"action": "save"}))
            .expect("saved");
        assert!(saved.scene == main && saved.also_unsaved.is_empty());
        assert_eq!(holds_edits(&mut client), "unsaved false");
        let open = json!({"action": "open", "path": "scenes/level.ron"});
        let opened: Status = client.call_as("scene", open).expect("opened");
        assert_eq!((opened.scene, opened.unsaved), (level, false));
        opened.entities
    };
    let mut stepper = Stepper::default();
    let entities = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(entities, 1);
    let text = fs::read_to_string(&file).expect("read");
    assert!(text.contains("5.0") && text.contains("stone.png"), "{text}");
}

/// `scene`'s `new` while a copy plays stops the copy, empties the scene and plays a copy of that.
///
/// The run's ticks go on.
#[test]
fn a_scene_emptied_while_a_copy_plays_keeps_the_runs_ticks() {
    let (mut api, session) = started("Api Scene Playing");
    let dir = Scratch::new("api-scene-playing");
    scenes::project(&dir.0, 1);
    let mut cx = scenes::started(&dir.0);
    let mut stack = Stack::default();
    stack.play(&mut cx, 0);
    let client = move |mut client: Client| {
        let ticked = loop {
            let status: Status = client.call_as("status", ()).expect("a status");
            if status.ticks > 0 {
                break status;
            }
        };
        let new = json!({"action": "new", "discard": true});
        let emptied: Status = client.call_as("scene", new).expect("emptied");
        (ticked, emptied)
    };
    let (ticked, emptied) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut Stepper::default(),
        session,
        client,
        |_, _, _| {},
    );
    assert!(
        emptied.ticks >= ticked.ticks,
        "{emptied:?} after {ticked:?}"
    );
    assert!(!emptied.stopped && emptied.entities == 0);
    assert!(cx.dev.edited.is_some(), "a copy of the empty scene plays");
}

/// `cells` reads a world's cells.
///
/// It reads those whose files the folder holds, those in, their streamed roots, and the streaming
/// sources. The streaming sources include the viewport's viewpoint while stopped. A world without
/// `Cells` has none.
#[test]
fn a_client_reads_the_worlds_cells() {
    let (mut api, session) = started("Api Cells");
    let dir = Scratch::new("api-cells");
    let root = crate::cells::tests::project(&dir.0);
    let mut cx = Context::seeded(1).root(root);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    stepper.stop();
    let read = |client: &mut Client| {
        let list = client.call_as::<gg_api::CellList>("cells", ());
        list.expect("the cells")
    };
    let none = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session.clone(),
        move |mut client| read(&mut client),
        |_, _, _| {},
    );
    assert_eq!(none, gg_api::CellList::default());
    let world = cx.world_mut();
    let cells = world.spawn(crate::Cells {
        folder: "cells".to_owned(),
        size: 10.0,
    });
    let at = Transform {
        translation: DVec3::new(5.0, 0.0, 0.0),
        ..Transform::IDENTITY
    };
    let source = world.spawn((at, crate::StreamingSource { radius: 10.0 }));
    let ids = [cells, source].map(|entity| world.id(entity).expect("alive").to_string());
    let viewpoint = json!({"position": [35, 0, 0], "rotation": [0, 0, 0, 1],
        "projection": {"Orthographic": {"height": 2, "near": -1, "far": 1}}});
    let client = move |mut client: Client| {
        let cells_in = |list: &gg_api::CellList| {
            let world = list.world.as_ref().expect("a world of cells");
            world.cells.iter().filter(|cell| cell.is_in).count()
        };
        let near = loop {
            let list = read(&mut client);
            if cells_in(&list) == 2 {
                break list;
            }
        };
        let viewport = json!({"viewpoint": viewpoint});
        client.call_as::<Value>("viewport", viewport).expect("set");
        let all = loop {
            let list = read(&mut client);
            if cells_in(&list) == 4 {
                break list;
            }
        };
        (near, all)
    };
    let (near, all) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, cx, _| cx.stream_stopped(),
    );
    let near = near.world.expect("a world of cells");
    assert_eq!(
        (near.entity.as_str(), near.folder.as_str(), near.size),
        (ids[0].as_str(), "cells", 10.0)
    );
    let source = gg_api::StreamingSourceAt {
        entity: Some(ids[1].clone()),
        position: [5.0, 0.0, 0.0],
        radius: 10.0,
    };
    assert_eq!(near.sources, std::slice::from_ref(&source));
    let cell = |x: i32, is_in: bool| gg_api::CellAt {
        cell: [x, 0, 0],
        file: true,
        made: false,
        is_in,
        coming: false,
        refused: false,
        kept: 0,
        roots: usize::from(is_in),
        unsaved: false,
    };
    let expected = [cell(0, true), cell(1, true), cell(2, false), cell(3, false)];
    assert_eq!(near.cells, expected);
    let all = all.world.expect("a world of cells");
    let viewport = gg_api::StreamingSourceAt {
        entity: None,
        position: [35.0, 0.0, 0.0],
        radius: 512.0,
    };
    assert_eq!(all.sources, [source, viewport]);
}

/// `scene` is refused where it can't work.
///
/// It's refused with `api.no_scene` for `open` and `new` in a recorded run (they save) and a
/// lockstep host (it saves through its watch), and for everything in a lockstep joiner. It's
/// refused with `engine.no_project` outside a project's game.
#[test]
fn scenes_are_refused_where_the_run_cant_have_them() {
    let (mut api, session) = started("Api No Scenes");
    let dir = Scratch::new("api-no-scenes");
    scenes::project(&dir.0, 1);
    let mut stepper = Stepper::default();
    stepper.pause();
    let asked = [
        json!({"action": "new", "discard": true}),
        json!({"action": "open", "path": "scenes/main.ron", "discard": true}),
        json!({"action": "save"}),
    ];
    let ask = move |mut client: Client| {
        let asked = asked.map(|params| client.call("scene", params).err().map(|f| f.code));
        asked.to_vec()
    };
    let mut recorded = Stack::default();
    let recorder = Recorder::create(&dir.0.join("run.recording"), "Tested");
    recorded.record(recorder.expect("created"));
    let mut peer = Stack::default();
    let net = Net::Host(crate::args::Listen::at("127.0.0.1:0"));
    let code = crate::net::TESTED;
    peer.lockstep(Lockstep::start(&net, code, "Tested", crate::net::BUILD, &[]).expect("hosting"));
    let mut joiner = Stack::default();
    let net = Net::Join(crate::args::Endpoint::Address("127.0.0.1:9".to_owned()));
    joiner
        .lockstep(Lockstep::start(&net, code, "Tested", crate::net::BUILD, &[]).expect("joining"));
    let no_scene = Some("api.no_scene".to_owned());
    let no_project = Some("engine.no_project".to_owned());
    for (stack, project, codes) in [
        (
            &mut recorded,
            true,
            [no_scene.clone(), no_scene.clone(), None],
        ),
        (&mut peer, true, [no_scene.clone(), no_scene.clone(), None]),
        (
            &mut joiner,
            true,
            [no_scene.clone(), no_scene.clone(), no_scene],
        ),
        (
            &mut Stack::default(),
            false,
            [no_project.clone(), no_project.clone(), no_project],
        ),
    ] {
        let mut cx = if project {
            scenes::started(&dir.0)
        } else {
            Context::seeded(4)
        };
        let got = serving(
            &mut api,
            &mut cx,
            stack,
            &mut stepper,
            session.clone(),
            ask.clone(),
            |_, _, _| {},
        );
        assert_eq!(got, codes, "project: {project}");
    }
}

/// What [`a_client_saves_an_entity_as_a_prefab_linked_in_its_place`]'s client gets.
struct Prefabbed {
    saved: SavedPrefab,
    root: Value,
    bulb: Value,
    renamed: Value,
    reverted: Value,
    refused: Vec<String>,
    again: SavedPrefab,
}

/// A client saves an entity's subtree as a prefab.
///
/// - The prefab is written with its ID file in `prefabs`, named after the entity. A taken name is
///   numbered.
/// - The entity links to the prefab under the subtree's IDs, as an edit that `undo` unlinks.
/// - `entity` answers how an instance differs from its prefab. `revert` sets it back.
/// - Refused with a code: an instance's entity or root, an existing file, a path outside the root
///   or not a prefab's.
#[test]
fn a_client_saves_an_entity_as_a_prefab_linked_in_its_place() {
    let (mut api, session) = started("Api Prefabs");
    let dir = Scratch::new("api-prefabs");
    scenes::project(&dir.0, 0);
    let transform = "Transform: (translation: (2.0, 0.0, 0.0), rotation: (0.0, 0.0, 0.0, \
                         1.0), scale: (1.0, 1.0, 1.0))";
    let main = format!(
        "(entities: {{\"0000000000000a01\": (Name: (\"Big Lamp\"), {transform}), \
             \"0000000000000a02\": (Name: (\"bulb\"), Parent: (\"0000000000000a01\"))}})\n"
    );
    scenes::save(&dir.0.join("scenes").join("main.ron"), &main, 0);
    let mut cx = scenes::started(&dir.0);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    stepper.pause();
    let (root, bulb) = ("0000000000000a01", "0000000000000a02");
    let client = move |mut client: Client| {
        let entity = |client: &mut Client, id: &str| -> Value {
            let answer = client.call("entity", json!({"id": id})).expect("an entity");
            serde_json::from_str(answer.get()).expect("JSON")
        };
        let save = |client: &mut Client, params: Value| {
            client.call_as::<SavedPrefab>("save_prefab", params)
        };
        let saved = save(&mut client, json!({"id": root})).expect("saved");
        let (root_read, bulb_read) = (entity(&mut client, root), entity(&mut client, bulb));
        let set = json!({"set": {"id": bulb, "component": "Name", "path": "0",
            "value": "globe"}});
        let apply = |client: &mut Client, operation: Value| {
            let operations = json!({"operations": [operation]});
            client
                .call_as::<Applied>("apply", operations)
                .expect("applied");
        };
        apply(&mut client, set);
        let renamed = entity(&mut client, bulb);
        apply(
            &mut client,
            json!({"revert": {"id": bulb, "component": "Name"}}),
        );
        let reverted = entity(&mut client, bulb);
        let mut refused = vec![
            save(&mut client, json!({"id": root})),
            save(&mut client, json!({"id": bulb})),
        ];
        for _ in 0..3 {
            client.call("undo", Value::Null).expect("undone");
        }
        for path in [
            "prefabs/big_lamp.prefab",
            "../outside.prefab",
            "prefabs/x.ron",
        ] {
            refused.push(save(&mut client, json!({"id": root, "path": path})));
        }
        let refused = refused
            .into_iter()
            .map(|refused| refused.expect_err("refused").code);
        let again = save(&mut client, json!({"id": root})).expect("saved again");
        Prefabbed {
            saved,
            root: root_read,
            bulb: bulb_read,
            renamed,
            reverted,
            refused: refused.collect(),
            again,
        }
    };
    let got = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(got.saved.path, "prefabs/big_lamp.prefab");
    let file = dir.0.join("prefabs").join("big_lamp.prefab");
    let meta = gg_api::asset::Meta::read(&gg_api::asset::Meta::path(&file)).expect("its ID");
    assert_eq!(got.saved.name, meta.id.to_string(), "named by its ID");
    let instance = |read: &Value| -> gg_api::Instanced {
        serde_json::from_value(read["instance"].clone()).expect("an instance's")
    };
    let linked = instance(&got.root);
    assert_eq!(
        (&*linked.root, linked.link.as_deref()),
        (root, Some("prefabs/big_lamp.prefab"))
    );
    assert!(
        linked.overrides.is_empty() && linked.added.is_empty(),
        "{linked:?}"
    );
    let given = instance(&got.bulb);
    assert_eq!(
        (&*given.root, &*given.prefab),
        (root, "prefabs/big_lamp.prefab")
    );
    assert_eq!(given.link, None);
    let renamed = instance(&got.renamed).overrides;
    assert_eq!(
        renamed.get("Name").map(Vec::as_slice),
        Some(&[String::new()][..])
    );
    assert!(instance(&got.reverted).overrides.is_empty());
    let expected = [
        "scene.prefab_variant",
        "ecs.prefab_entity",
        "asset.exists",
        "asset.outside_root",
        "api.bad_params",
    ];
    assert_eq!(got.refused, expected);
    assert_eq!(got.again.path, "prefabs/big_lamp-2.prefab");
    // Linked again under the subtree's IDs; the prefab's root at its origin.
    let world = cx.world();
    let [root, bulb] = [root, bulb].map(|id| world.entity(id.parse().unwrap()).unwrap());
    assert!(world.get::<PrefabRoot>(root).is_some());
    assert_eq!(world.parent(bulb).expect("alive"), Some(root));
    let text = fs::read_to_string(&file).expect("written");
    assert!(text.contains("translation: (0.0, 0.0, 0.0)"), "{text}");
    assert!(text.contains("Name: (\"bulb\")"), "{text}");
}

/// A client lists the assets under the root.
///
/// It gets a page of a kind or of all, each asset with its ID and whether a layer added it. The
/// listing writes missing IDs, because it scans first. It also gets ID files whose assets are
/// missing. It's refused with a code without a root or where the root is missing.
#[test]
fn a_client_lists_the_assets_under_the_root_with_their_ids() {
    use gg_api::asset::{AssetId, Meta};

    let (mut api, session) = started("Api Assets");
    let dir = Scratch::new("api-assets");
    let write = |name: &str, bytes: &[u8]| {
        let path = dir.0.join(name);
        fs::create_dir_all(path.parent().expect("a folder")).expect("a directory");
        fs::write(path, bytes).expect("written");
    };
    let meta = |id: &str| Meta::new(id.parse().expect("an ID"));
    let png =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[9; 4], None);
    write("assets/a.png", &png);
    write("assets/b.png", &png);
    write(
        "assets/b.png.meta",
        meta("5f3c9a1e07b2d846").text().as_bytes(),
    );
    write("models/m.glb", b"");
    write("scenes/x.ron", b"(entities: {})\n");
    write(
        "assets/gone.png.meta",
        meta("0a1b2c3d4e5f6071").text().as_bytes(),
    );
    let mut cx = Context::seeded(2).root(dir.0.clone());
    cx.add_texture("b", dir.0.join("assets/b.png"))
        .expect("a texture");
    let mut stepper = Stepper::default();
    let ask = |mut client: Client| {
        let mut list = |params: Value| {
            let list = client.call_as::<AssetList>("assets", params);
            list.expect("a list")
        };
        [
            list(Value::Null),
            list(json!({"kind": "model"})),
            list(json!({"skip": 1, "take": 1})),
            list(json!({})),
        ]
    };
    let [all, models, page, again] = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session.clone(),
        ask,
        |_, _, _| {},
    );
    let paths = |list: &AssetList| -> Vec<String> {
        list.assets.iter().map(|asset| asset.path.clone()).collect()
    };
    assert_eq!(all.total, 3);
    assert_eq!(
        paths(&all),
        ["assets/a.png", "assets/b.png", "models/m.glb"]
    );
    let a = all.assets[0].id.as_deref().expect("written");
    let a: AssetId = a.parse().expect("16 hex digits");
    let written = Meta::read(&dir.0.join("assets/a.png.meta")).expect("its ID file");
    assert_eq!(written.id, a);
    assert_eq!(all.assets[1].id.as_deref(), Some("5f3c9a1e07b2d846"));
    let loaded: Vec<bool> = all.assets.iter().map(|asset| asset.loaded).collect();
    assert_eq!(loaded, [false, true, false]);
    assert_eq!(all.assets[0].loaded_sha256, None);
    assert_eq!(
        all.assets[1].loaded_sha256,
        Some(gg_api::asset::sha256(&png))
    );
    assert!(
        all.assets.iter().all(|asset| asset.problem.is_none()),
        "{all:?}"
    );
    let gone = ListedOrphan {
        path: "assets/gone.png.meta".to_owned(),
        kind: AssetKind::Texture,
        id: Some("0a1b2c3d4e5f6071".to_owned()),
    };
    assert_eq!(all.orphans, [gone]);
    assert_eq!(
        (models.total, paths(&models)),
        (1, vec!["models/m.glb".to_owned()])
    );
    assert_eq!(models.assets[0].kind, AssetKind::Model);
    assert!(models.orphans.is_empty(), "the orphan's asset is a texture");
    assert_eq!(
        (page.total, paths(&page)),
        (3, vec!["assets/b.png".to_owned()])
    );
    assert_eq!(again, all, "the same IDs");

    // With a thread watching the root, each answers once the thread has looked since it came. A
    // renamed asset is listed at its new path with its ID, still loaded. A new one has its ID
    // written.
    cx.start_assets(true, true);
    assert!(cx.watches_assets());
    let [b, c, d] = ["b", "c", "d"].map(|name| dir.0.join(format!("assets/{name}.png")));
    let other =
        crate::image::tests::png(png::ColorType::Rgba, png::BitDepth::Eight, 1, &[7; 4], None);
    let ask = move |mut client: Client| {
        let mut list = || client.call_as::<AssetList>("assets", json!({}));
        let first = list().expect("a list");
        fs::rename(&b, &c).expect("renamed");
        fs::write(&d, other).expect("written");
        (first, list().expect("a list"))
    };
    let (first, after) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session.clone(),
        ask,
        |_, cx, _| cx.take_assets(),
    );
    assert_eq!(first.assets, all.assets);
    let expected = [
        "assets/a.png",
        "assets/c.png",
        "assets/d.png",
        "models/m.glb",
    ];
    assert_eq!(paths(&after), expected);
    let c = &after.assets[1];
    assert_eq!(c.loaded_sha256, all.assets[1].loaded_sha256);
    assert_eq!(
        (c.id.as_deref(), c.loaded),
        (Some("5f3c9a1e07b2d846"), true)
    );
    let written = Meta::read(&dir.0.join("assets/d.png.meta")).expect("its ID file");
    assert_eq!(after.assets[2].id, Some(written.id.to_string()));
    assert_eq!(after.orphans, all.orphans, "b.png's ID file moved");

    let refusals = [
        (Context::seeded(3), "engine.no_root"),
        (
            Context::seeded(3).root(dir.0.join("none")),
            "asset.unlisted",
        ),
    ];
    for (mut cx, code) in refusals {
        let refused = serving(
            &mut api,
            &mut cx,
            &mut Stack::default(),
            &mut stepper,
            session.clone(),
            |mut client: Client| client.call("assets", Value::Null).expect_err("refused"),
            |_, _, _| {},
        );
        assert_eq!(refused.code, code, "{}", refused.message);
    }
}

/// A scene saved counts as looked at once it has applied, or is refused for good, whatever came
/// with it: a prefab it links by an ID that only a scan finds, or one whose file is fixed since. A
/// new prefab does once it goes by its ID. A look asks for a scan only while a saved file needs it.
#[test]
fn files_count_as_looked_at_once_a_scene_refused_at_first_has_applied() {
    let dir = Scratch::new("api-files-looked");
    scenes::project(&dir.0, 1);
    let prefabs = dir.0.join("prefabs");
    fs::create_dir(&prefabs).expect("a directory");
    let mut cx = scenes::started(&dir.0);
    cx.start_assets(true, false);
    cx.add_prefabs(&prefabs).expect("none yet");
    let mut stack = Stack::default();
    // Runs frames until a `wait` asked now would answer, as `pulled` more files come, 50 ms apart,
    // which no scan holds before.
    let wait = |cx: &mut Context, stack: &mut Stack, pulled: u32| {
        let start = SystemTime::now();
        let asked = start.duration_since(SystemTime::UNIX_EPOCH);
        let asked = u64::try_from(asked.expect("after it").as_millis()).expect("fits") + 1;
        loop {
            let past = start.elapsed().expect("no step back");
            let more = u32::try_from(past.as_millis() / 50).expect("fits");
            if more < pulled {
                fs::write(dir.0.join(format!("{more}.wav")), "").expect("written");
            }
            crate::api::take_files(cx, stack);
            if files_looked(cx, stack).is_some_and(|looked| looked >= asked) {
                let applied = |n| cx.world().entity(scenes::part(n, 0xb2)).is_some();
                let reload = cx.dev.reload.clone();
                return (
                    reload.and_then(|reload| reload.error),
                    [0x10, 0x40].map(applied),
                );
            }
            assert!(past < Duration::from_secs(30));
            thread::sleep(Duration::from_millis(3));
        }
    };
    let asks = |cx: &Context, stack: &Stack| {
        let asked = cx.ask_assets().expect("a thread watches");
        files_looked(cx, stack);
        cx.ask_assets().expect("a thread watches") - asked - 1
    };
    wait(&mut cx, &mut stack, 0);
    let lamp = scenes::prefab(&[(0xa1, None), (0xb2, Some(0xa1))]);
    let refused = || Some("asset.no_prefab".to_owned());
    let named = |n: u32| format!("00000000000000f{n}");
    let meta = |n: u32| {
        let meta = gg_api::asset::Meta::new(named(n).parse().expect("an ID")).text();
        fs::write(prefabs.join(format!("{n}.prefab.meta")), meta).expect("written");
    };
    let four = prefabs.join("4.prefab");
    scenes::save(&four, &lamp, 0);
    meta(4);
    wait(&mut cx, &mut stack, 0);
    assert!(cx.world().assets().prefab(&named(4)).is_some());
    assert_eq!(asks(&cx, &stack), 0);
    let links = lamp.replace("Transform: ()", "PrefabRoot: (\"00000000000000f3\")");
    scenes::save(&four, &links, 2);
    wait(&mut cx, &mut stack, 0);
    assert_eq!(asks(&cx, &stack), 1);
    fs::remove_file(&four).expect("removed");
    assert_eq!(asks(&cx, &stack), 0);
    let mut links = String::new();
    for (n, broken) in [(1, false), (2, true)] {
        let id = named(n);
        let file = prefabs.join(format!("{n}.prefab"));
        let first = if broken { "(ent" } else { &*lamp };
        meta(n);
        scenes::save(&file, first, 0);
        let scene = match n {
            1 => scenes::lamp_scene(&id, ""),
            _ => {
                links = format!("\"0000000000000040\": (PrefabRoot: (\"{id}\"), Transform: ()),\n");
                scenes::lamp_scene("00000000000000f1", &links)
            }
        };
        scenes::save(&dir.0.join("scenes/main.ron"), &scene, 2 * u64::from(n));
        if broken {
            assert_eq!(wait(&mut cx, &mut stack, 0), (refused(), [true, false]));
            scenes::save(&file, &lamp, 2);
        }
        let pulled = if broken { 0 } else { 8 };
        let done = wait(&mut cx, &mut stack, pulled);
        assert_eq!(done, (None, [true, broken]), "{n}");
    }
    let gone = links.replace("00000000000000f2", "00000000000000f3");
    let scene = scenes::lamp_scene("00000000000000f1", &gone);
    scenes::save(&dir.0.join("scenes/main.ron"), &scene, 6);
    assert_eq!(wait(&mut cx, &mut stack, 0), (refused(), [true, true]));
}

/// A spectrogram of a sound under the root is written where asked and measures the sound. One of
/// a file that isn't there fails as a sound would. Compared with itself over a span, it measures
/// that span and differs nowhere.
#[test]
fn a_client_sees_a_sounds_spectrogram() {
    let (mut api, session) = started("Api Spectrogram");
    let dir = Scratch::new("api-spectrogram");
    fs::create_dir_all(dir.0.join("sounds")).expect("a directory");
    // A 1 kHz square wave, a tenth of a second at 48 kHz.
    let samples: Vec<i16> = (0..4_800)
        .map(|at| if at % 48 < 24 { 8_000 } else { -8_000 })
        .collect();
    fs::write(
        dir.0.join("sounds/buzz.wav"),
        crate::audio::tests::wav(&samples),
    )
    .expect("written");
    let mut cx = Context::seeded(2).root(dir.0.clone());
    let png = dir.0.join("buzz.png");
    let asked = json!({"sound": "sounds/buzz.wav", "path": png, "width": 40, "height": 30});
    let compared = dir.0.join("compared.png");
    let against = json!({
        "sound": "sounds/buzz.wav",
        "against": "sounds/buzz.wav",
        "seconds": [0.05, 0.1],
        "path": compared,
        "width": 16,
        "height": 8,
    });
    let ask = |mut client: Client| {
        let heard = client.call_as::<Heard>("spectrogram", asked);
        let missing = client.call_as::<Heard>("spectrogram", json!({"sound": "sounds/gone.wav"}));
        let compared = client.call_as::<Heard>("spectrogram", against);
        (
            heard.expect("a spectrogram"),
            missing.expect_err("no sound"),
            compared.expect("a comparison"),
        )
    };
    let (heard, missing, compared) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        ask,
        |_, _, _| {},
    );
    assert_eq!(
        (heard.path, heard.width, heard.height),
        (png.clone(), 40, 30)
    );
    assert_eq!((heard.facts.seconds, heard.facts.rate), (0.1, 48_000));
    assert!(
        (heard.facts.loudest_hz - 1_000.0).abs() < 25.0,
        "{:?}",
        heard.facts
    );
    let decoded = crate::decode_rgba8(fs::read(&png).expect("the PNG")).expect("a PNG");
    assert_eq!(decoded.0, [40, 30]);
    assert_eq!(missing.code, "asset.bad_sound", "{missing:?}");
    assert!(heard.compared.is_none());
    assert!((compared.facts.seconds - 0.05).abs() < 1e-9, "{compared:?}");
    let same = compared.compared.expect("compared");
    assert_eq!((same.distance_db, same.regions.len()), (0.0, 0));
    assert_eq!(same.against, compared.facts);
    let decoded = crate::decode_rgba8(fs::read(&compared.path).expect("the PNG")).expect("a PNG");
    assert_eq!(decoded.0, [16, 8]);
}

/// A recording under the root fits as a sound file written where asked, from the root, which
/// renders near it. A recording that isn't there fails as a sound would.
#[test]
fn a_client_fits_a_recording() {
    let (mut api, session) = started("Api Fit");
    let dir = Scratch::new("api-fit");
    fs::create_dir_all(dir.0.join("sounds")).expect("a directory");
    // A 440 Hz sine, faded in and out over a quarter of a second at 48 kHz.
    let samples: Vec<i16> = (0..12_000)
        .map(|at| {
            let fade = (at.min(12_000 - at) as f32 / 960.0).min(1.0);
            let turn = core::f32::consts::TAU * 440.0 * at as f32 / 48_000.0;
            (fade * 12_000.0 * gg_core::math::libm::sinf(turn)) as i16
        })
        .collect();
    fs::write(
        dir.0.join("sounds/hum.wav"),
        crate::audio::tests::wav(&samples),
    )
    .expect("written");
    let mut cx = Context::seeded(2).root(dir.0.clone());
    let asked = json!({"sound": "sounds/hum.wav", "path": "sounds/hum-fit.sound", "bands": 2});
    let ask = |mut client: Client| {
        let fitted = client.call_as::<Fitted>("fit_sound", asked);
        let missing = json!({"sound": "sounds/gone.wav", "path": "gone.sound"});
        let missing = client.call_as::<Fitted>("fit_sound", missing);
        (fitted.expect("a fit"), missing.expect_err("no recording"))
    };
    let (fitted, missing) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        ask,
        |_, _, _| {},
    );
    let path = dir.0.join("sounds/hum-fit.sound");
    assert_eq!((&fitted.path, fitted.tones), (&path, 1));
    let text = fs::read_to_string(&path).expect("the sound file");
    assert!(
        text.starts_with("// Fitted from sounds/hum.wav: 1 tone"),
        "{text}"
    );
    assert!(fitted.compared.distance_db < 4.0, "{fitted:?}\n{text}");
    assert_eq!(fitted.compared.against.seconds, 0.25);
    assert_eq!(missing.code, "asset.bad_sound", "{missing:?}");
    assert!(!dir.0.join("gone.sound").exists());
}

/// A sound file edited while a fit or a search ran keeps the edit, and one made meanwhile stays.
#[test]
fn a_sound_file_changed_during_a_search_keeps_the_change() {
    let dir = Scratch::new("api-sound-changed");
    fs::create_dir_all(&dir.0).expect("a directory");
    let path = dir.0.join("zap.sound");
    let read = || fs::read_to_string(&path).expect("the sound file");
    let none = super::files::held(&path);
    fs::write(&path, "edited").expect("written");
    let error = super::files::write_sound(&path, none, "found").expect_err("made meanwhile");
    assert_eq!(
        (error.code().as_str(), read().as_str()),
        ("api.sound_file", "edited")
    );
    let before = super::files::held(&path);
    fs::write(&path, "edited again").expect("written");
    super::files::write_sound(&path, before, "found").expect_err("edited meanwhile");
    assert_eq!(read(), "edited again");
    super::files::write_sound(&path, super::files::held(&path), "found").expect("written");
    assert_eq!(read(), "found");
}

/// A sound file under the root refined toward a recording is written where asked, nearer it, with
/// its comments kept. The file refined stays, and tries of 0 are refused.
#[test]
fn a_client_refines_a_sound_file() {
    let (mut api, session) = started("Api Refine");
    let dir = Scratch::new("api-refine");
    fs::create_dir_all(dir.0.join("sounds")).expect("a directory");
    let target = "Sound(seconds: 0.25, layers: [Tone(hz: 440, level: Envelope(decay: 0.2))])";
    fs::write(dir.0.join("sounds/target.sound"), target).expect("written");
    let guess = "// A guess.\nSound(seconds: 0.25, layers: [\n    Tone(hz: 415, level: Envelope(decay: 0.15)),\n])";
    fs::write(dir.0.join("sounds/guess.sound"), guess).expect("written");
    let mut cx = Context::seeded(2).root(dir.0.clone());
    let ask = |mut client: Client| {
        let asked = json!({"sound": "sounds/guess.sound", "against": "sounds/target.sound",
                           "path": "sounds/near.sound", "tries": 12});
        let refined = client.call_as::<Refined>("refine_sound", asked);
        let none = json!({"sound": "sounds/guess.sound", "against": "sounds/target.sound",
                         "tries": 0});
        let none = client.call_as::<Refined>("refine_sound", none);
        (refined.expect("refined"), none.expect_err("no tries"))
    };
    let (refined, none) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        ask,
        |_, _, _| {},
    );
    let path = dir.0.join("sounds/near.sound");
    assert_eq!((&refined.path, refined.numbers), (&path, 2));
    assert!(refined.changed >= 1, "{refined:?}");
    assert!(
        refined.compared.distance_db < refined.before_db - 1.0,
        "{refined:?}"
    );
    // A dozen tries, as slow runners take a debug build's tries a few at a time; the search
    // itself is refine.rs's tests'.
    assert_eq!(refined.tries, 12, "{refined:?}");
    let text = fs::read_to_string(&path).expect("the sound file");
    assert!(
        text.starts_with("// A guess.\nSound(seconds: 0.25, layers: [\n"),
        "{text}"
    );
    // Only the moved numbers rewritten, toward the target's 440 Hz and decay of 0.2 s.
    assert!(
        !text.contains("hz: 415,") || !text.contains("decay: 0.15)"),
        "{text}"
    );
    assert!(text.ends_with(")),\n])"), "{text}");
    let kept = fs::read_to_string(dir.0.join("sounds/guess.sound")).expect("the guess");
    assert_eq!(kept, guess);
    assert_eq!(none.code, "api.bad_params", "{none:?}");
}

/// An `assets` waiting for a look at the root is answered as frames pause, from the database as is.
#[test]
fn an_assets_waiting_for_a_look_is_answered_as_frames_pause() {
    let (mut api, _) = started("Api Paused Assets");
    let dir = Scratch::new("api-paused-assets");
    fs::create_dir_all(&dir.0).expect("a directory");
    fs::write(dir.0.join("a.png"), "").expect("an asset");
    let cx = Context::seeded(2).root(dir.0.clone());
    let (to, answers) = mpsc::channel();
    api.listing.push(Listing {
        reply: reply(7, &to),
        look: u64::MAX,
        kind: None,
        skip: 0,
        take: 10,
    });
    api.frames_paused(&cx);
    let (answer, _) = answers.try_recv().expect("answered");
    assert!(answer.contains("\"a.png\""), "{answer}");
    assert!(api.listing.is_empty());
}

/// A patch that can't apply is answered with `api.patch`.
///
/// Here the patch is a table reference past any `main`, which a test's build refuses either way
/// (see `patch`'s tests). A recording holds no patch that didn't apply.
#[test]
fn a_patch_that_cant_apply_is_refused() {
    let (mut api, session) = started("Api Patches");
    let mut stepper = Stepper::default();
    let dir = Scratch::new("api-patch-recorded");
    std::fs::create_dir_all(&dir.0).expect("a directory");
    let path = dir.0.join("run.recording");
    let mut recorded = Stack::default();
    recorded.record(Recorder::create(&path, "Tested").expect("created"));
    let client = |mut client: Client| {
        let table = json!({
            "lib": std::env::temp_dir().join("patch.dll"),
            "map": {},
            "aslr_reference": u64::MAX,
            "new_base_address": 0,
            "ifunc_count": 0,
        });
        let call = client.call("patch", json!({ "table": table }));
        call.expect_err("refused")
    };
    for stack in [&mut Stack::default(), &mut recorded] {
        let refused = serving(
            &mut api,
            &mut Context::seeded(7),
            stack,
            &mut stepper,
            session.clone(),
            client,
            |_, _, _| {},
        );
        assert_eq!(refused.code, "api.patch", "{}", refused.message);
    }
    let text = std::fs::read_to_string(&path).expect("the recording");
    assert!(
        !text.lines().any(|line| line.starts_with("patch ")),
        "{text}"
    );
}

/// A `patch` that restarts the game in place is refused with `api.restart`, writing nothing,
/// unless the run can restart.
///
/// The run can if its app names its function, and it's neither recorded nor networked. Then, if
/// the process takes the table, the patch writes the snapshot with the code the run runs, holds
/// the restart for the main loop, and answers with how the restart went.
#[test]
fn a_restart_in_place_snapshots_first_and_is_refused_unless_the_game_can() {
    let (mut api, session) = started("Api Restarts");
    let dir = Scratch::new("api-restart");
    std::fs::create_dir_all(&dir.0).expect("a directory");
    let path = dir.0.join("restart.snapshot");
    let ask = |path: std::path::PathBuf| {
        move |mut client: Client| {
            let table = json!({
                "lib": std::env::temp_dir().join("patch.dll"),
                "map": {},
                "aslr_reference": 0,
                "new_base_address": 0,
                "ifunc_count": 0,
            });
            let params = json!({ "table": table, "restart": path });
            client.call_as::<gg_api::Patched>("patch", params)
        }
    };
    let mut stepper = Stepper::default();
    stepper.start_at(5);
    let mut recorded = Stack::default();
    let recording = dir.0.join("run.recording");
    recorded.record(Recorder::create(&recording, "Tested").expect("created"));
    for (hot, stack) in [(false, &mut Stack::default()), (true, &mut recorded)] {
        api.written.hot = hot;
        let refused = serving(
            &mut api,
            &mut Context::seeded(7),
            stack,
            &mut stepper,
            session.clone(),
            ask(path.clone()),
            |_, _, _| {},
        );
        let refused = refused.expect_err("refused");
        assert_eq!(refused.code, "api.restart", "{}", refused.message);
        assert!(!path.exists());
    }
    // A build whose `main` subsecond can't find refuses every patch, before writing anything.
    if crate::patch::aslr_reference() == 0 {
        let refused = serving(
            &mut api,
            &mut Context::seeded(7),
            &mut Stack::default(),
            &mut stepper,
            session,
            ask(path.clone()),
            |_, _, _| {},
        );
        assert_eq!(refused.expect_err("refused").code, "api.patch");
        assert!(!path.exists());
        return;
    }
    let mut held = None;
    let patched = serving(
        &mut api,
        &mut Context::seeded(7),
        &mut Stack::default(),
        &mut stepper,
        session,
        ask(path.clone()),
        |api, _, stepper| {
            if let Some(restart) = api.take_restart() {
                let file = std::fs::read(&restart.snapshot).expect("written first");
                assert!(file.starts_with(b"gg-snapshot "));
                held = Some(restart.snapshot);
                let restarted = gg_api::Restarted {
                    snapshot_ms: restart.snapshot_ms,
                    teardown_ms: 1,
                    apply_ms: 2,
                    build_ms: 3,
                    restore_ms: 4,
                    loaded: Some(0x4000),
                };
                api.restarted(Ok(restarted), stepper.ticks);
            }
        },
    );
    let patched = patched.expect("restarted");
    assert_eq!(held, Some(path));
    let restarted = patched.restarted.expect("how it went");
    assert_eq!((restarted.build_ms, restarted.restore_ms), (3, 4));
}

/// A capture rides with handed-off frames until one that rendered brings the view back.
///
/// What comes back is an error, or the view, which is written as a PNG.
#[test]
fn a_capture_rides_with_frames_until_one_brings_the_view_back() {
    let (mut api, session) = started("Api Captures");
    let mut cx = Context::seeded(4);
    let mut stepper = Stepper::default();
    let dir = Scratch::new("api-capture");
    fs::create_dir_all(&dir.0).expect("a directory");
    let path = dir.0.join("view.png");
    let asked = path.clone();
    let client = move |mut client: Client| {
        let refused = client.call("capture", Value::Null).expect_err("no view");
        let captured: Captured =
            (client.call_as("capture", json!({"path": asked}))).expect("a capture");
        (refused.code, captured)
    };
    let mut frame = Extracted::default();
    let mut rides = 0;
    let (refused, captured) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |api, cx, stepper| {
            // The frame that rode with a capture comes back; the first two rode with each had
            // nothing to render into.
            if frame.dev.capture {
                rides += 1;
                frame.dev.captured = match rides {
                    3 => Some(Err(Error::new(codes::API_NO_VIEW, "the view has no area"))),
                    6 => Some(Ok(Shot {
                        size: [2, 1],
                        pixels: vec![255, 0, 0, 255, 0, 128, 255, 9],
                    })),
                    _ => None,
                };
            }
            api.frame_back(&mut frame, cx, stepper);
        },
    );
    assert_eq!(refused, "api.no_view");
    assert_eq!(captured.path, Some(path.clone()));
    assert_eq!(captured.pixel, None, "none was asked for");
    assert_eq!((captured.width, captured.height), (2, 1));
    let file = fs::File::open(&path).expect("the PNG");
    let mut reader = (png::Decoder::new(std::io::BufReader::new(file)).read_info()).expect("a PNG");
    let mut pixels = vec![0; reader.output_buffer_size().expect("a size")];
    let info = reader.next_frame(&mut pixels).expect("its pixels");
    assert_eq!(info.color_type, png::ColorType::Rgb);
    let rgb = &pixels[..info.buffer_size()];
    assert_eq!(rgb, [255, 0, 0, 0, 128, 255], "alpha goes");
    assert!(!frame.dev.capture, "nothing rides once both are answered");
}

/// The RGB bytes of the PNG at `path`, and its size.
fn png_rgb(path: &Path) -> (Vec<u8>, [u32; 2]) {
    let file = fs::File::open(path).expect("the PNG");
    let mut reader = (png::Decoder::new(std::io::BufReader::new(file)).read_info()).expect("a PNG");
    let mut pixels = vec![0; reader.output_buffer_size().expect("a size")];
    let info = reader.next_frame(&mut pixels).expect("its pixels");
    pixels.truncate(info.buffer_size());
    (pixels, [info.width, info.height])
}

/// A viewpoint at `z`, looking down -Z, as the tool API gives one.
fn at_z(z: f32) -> gg_api::Viewpoint {
    gg_api::Viewpoint {
        position: [0.0, 0.0, f64::from(z)],
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
    }
}

/// A restart in place's new context takes the viewport the clients set, revision included, so an
/// embedded run's tool keeps its camera and cap.
#[test]
fn a_restarted_context_takes_the_clients_viewport() {
    let (mut api, _) = started("Api Rehanded");
    let mut cx = Context::seeded(4);
    let given = gg_api::ViewportSettings {
        viewpoint: Some(Some(at_z(3.0))),
        max_fps: Some(std::num::NonZeroU32::new(30)),
        ..gg_api::ViewportSettings::default()
    };
    api.set_viewport(&mut cx, given, "editor");
    let mut restored = Context::seeded(4);
    assert_eq!(restored.dev.viewport.revision, 0, "a new context's");
    api.hand_viewport(&mut restored);
    let (set, handed) = (&cx.dev.viewport, &restored.dev.viewport);
    assert_eq!(handed.revision, set.revision);
    assert!(handed.revision > 0);
    assert_eq!(handed.max_fps, std::num::NonZeroU32::new(30));
    let at = handed.viewpoint.expect("the client's viewpoint").position;
    assert_eq!(at.z, 3.0);
}

/// A film is refused as its docs say.
///
/// Frames draw from the first viewpoint while what's on its way delays them. Then they are read
/// back in turn, none skipped, from the next viewpoint (the last held). They are cropped to the
/// rect and written as numbered PNGs. The answer waits for all frames. The viewport's viewpoint
/// draws again after.
#[test]
fn frames_are_captured_in_a_row_from_their_viewpoints() {
    let (mut api, session) = started("Api Frames");
    let mut cx = Context::seeded(4);
    let mut stepper = Stepper::default();
    let dir = Scratch::new("api-frames");
    fs::create_dir_all(&dir.0).expect("a directory");
    let asked = dir.0.clone();
    let client = move |mut client: Client| {
        let viewport = json!({"viewpoint": at_z(9.0)});
        client.call("viewport", viewport).expect("a viewport");
        let refused: Vec<String> = [
            json!({"dir": "frames", "count": 3}),
            json!({"dir": asked.join("none"), "count": 3}),
            json!({"dir": asked, "count": 0}),
            json!({"dir": asked, "count": gg_api::MOST_FRAMES + 1}),
            json!({"dir": asked, "count": 3, "rect": [0, 0, 0, 2]}),
            json!({"dir": asked, "count": 1, "rect": [0, 0, 40_000, 40_000]}),
            json!({"dir": asked, "count": 3, "viewpoints": [
                {"position": [0, 0, 1], "rotation": [0, 0, 0, 0],
                "projection": {"Perspective": {"fov": 1.0, "near": 0.1}}}]}),
        ]
        .into_iter()
        .map(|params| client.call("frames", params).expect_err("refused").code)
        .collect();
        let params = json!({"dir": asked, "count": 3, "rect": [1, 0, 2, 2],
            "viewpoints": [at_z(1.0), at_z(2.0)]});
        let framed: Framed = client.call_as("frames", params).expect("the frames");
        (refused, framed)
    };
    let mut frame = Extracted::default();
    // Frames handed off for the film while it waited, and how many rendered.
    let (mut waiting, mut rendered) = (Vec::new(), 0u8);
    let mut drawn_from = Viewpoint::default();
    let (refused, framed) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |api, cx, stepper| {
            // The last frame comes back, drawn from the viewport's viewpoint as made. Each pixel is
            // its place and the frame's number.
            frame.viewpoint = drawn_from;
            if frame.dev.capture {
                rendered += 1;
                let pixels = (0..2u8).flat_map(|y| (0..4u8).map(move |x| (x, y)));
                let pixels = pixels.flat_map(|(x, y)| [x, y, rendered, 255]).collect();
                frame.dev.captured = Some(Ok(Shot {
                    size: [4, 2],
                    pixels,
                }));
            }
            // What a film's first two frames back showed was on its way.
            let film = api.films.first().filter(|film| !film.started);
            if film.is_some() {
                waiting.push(cx.dev.viewport.viewpoint);
            }
            frame.loading = u32::from(film.is_some() && waiting.len() <= 2);
            api.frame_back(&mut frame, cx, stepper);
            drawn_from = cx.dev.viewport.viewpoint.unwrap_or_default();
        },
    );
    assert_eq!(refused, ["api.bad_params"; 7]);
    let first = Some(engine_viewpoint(&at_z(1.0)));
    assert!(waiting.len() >= 3, "it waits out what's on its way");
    assert!(waiting.iter().all(|viewpoint| *viewpoint == first));
    let viewpoints: Vec<[f64; 3]> = (framed.frames.iter())
        .map(|shot| shot.viewpoint.position)
        .collect();
    assert_eq!(
        viewpoints,
        [[0.0, 0.0, 1.0], [0.0, 0.0, 2.0], [0.0, 0.0, 2.0]]
    );
    let mut numbers = Vec::new();
    for (at, shot) in framed.frames.iter().enumerate() {
        let path = dir.0.join(format!("frame-{:04}.png", at + 1));
        assert_eq!(shot.path, path);
        assert_eq!((shot.width, shot.height, shot.streaming), (2, 2, false));
        let (rgb, size) = png_rgb(&path);
        assert_eq!(size, [2, 2]);
        let number = rgb[2];
        assert_eq!(
            rgb,
            [1, 0, number, 2, 0, number, 1, 1, number, 2, 1, number]
        );
        numbers.push(number);
    }
    assert!(
        numbers.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{numbers:?}"
    );
    assert_eq!(
        cx.dev.viewport.viewpoint,
        Some(engine_viewpoint(&at_z(9.0)))
    );
    assert!(!frame.dev.capture, "nothing reads its view back after them");
}

/// A frame of a film that comes back without its view fails the film.
#[test]
fn frames_fail_at_a_frame_back_without_its_view() {
    let (mut api, session) = started("Api Frames Failing");
    let mut cx = Context::seeded(4);
    let mut stepper = Stepper::default();
    let dir = Scratch::new("api-frames-failing");
    fs::create_dir_all(&dir.0).expect("a directory");
    let asked = dir.0.clone();
    let client = move |mut client: Client| {
        let params = json!({"dir": asked, "count": 3});
        client
            .call("frames", params)
            .expect_err("a frame lost")
            .code
    };
    let mut frame = Extracted::default();
    let mut rendered = 0;
    let refused = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |api, cx, stepper| {
            if frame.dev.capture {
                rendered += 1;
                frame.dev.captured = (rendered != 2).then(|| {
                    Ok(Shot {
                        size: [1, 1],
                        pixels: vec![0; 4],
                    })
                });
            }
            api.frame_back(&mut frame, cx, stepper);
        },
    );
    assert_eq!(refused, "api.no_view");
    assert!(api.films.is_empty());
    assert!(!fs::exists(dir.0.join("frame-0001.png")).expect("a look"));
}

/// A client's input reaches the layers as the window's would, in order.
///
/// The cursor over the view is taken to window pixels. Each answer, and the status, says what the
/// client's inputs hold down. A press of what's down already is named, because it changes nothing.
#[test]
fn input_reaches_the_layers_as_the_windows_would() {
    let (mut api, session) = started("Api Input");
    let mut cx = Context::seeded(5);
    let view = Viewport {
        origin: [10, 20],
        size: [100, 50],
    };
    cx.extract(&mut Extracted::default(), view);
    let mut stepper = Stepper::default();
    let client = |mut client: Client| {
        let events = json!({"events": [
            {"key": {"key": "KeyW", "pressed": true}},
            {"key": {"key": "KeyA", "pressed": true}},
            {"key": {"key": "KeyA", "pressed": false}},
            {"key": {"key": "MetaLeft", "pressed": true}},
            {"button": {"button": "left", "pressed": true}},
            {"cursor": [3, 4.5]},
        ]});
        let first: gg_api::Handed = client.call_as("input", events).expect("the input");
        let again = json!({"events": [
            {"key": {"key": "KeyS", "pressed": true}},
            {"key": {"key": "KeyW", "pressed": true}},
            {"key": {"key": "KeyW", "pressed": true, "repeat": true}},
            {"key": {"key": "KeyS", "pressed": false}},
        ]});
        let again: gg_api::Handed = client.call_as("input", again).expect("the input");
        let status: Status = client.call_as("status", ()).expect("a status");
        (first, again, status.held)
    };
    let (first, again, held) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(first.held, ["KeyW", "MetaLeft", "mouse left"]);
    assert!(first.already_down.is_empty());
    assert_eq!(again.held, first.held);
    assert_eq!(again.already_down, ["KeyW"], "a repeat isn't a press");
    assert_eq!(held, again.held);
    let input = cx.input();
    assert!(input.key_down(Key::KeyW));
    assert!(!input.key_down(Key::KeyA), "released after its press");
    assert!(input.key_down(Key::SuperLeft), "by its W3C name");
    assert!(input.button_down(MouseButton::Left));
    assert_eq!(input.cursor(), Some([13.0, 24.5]));
}

/// A client's cursor takes the prompts from a pad at its first move, though it comes from nowhere
/// and in one jump, as a hand's doesn't.
#[test]
fn a_clients_cursor_takes_the_prompts_from_a_pad() {
    let (mut api, session) = started("Api Input Device");
    let mut cx = Context::seeded(5);
    let mut stepper = Stepper::default();
    let client = |mut client: Client| {
        let mut input = |events: Value| {
            let events = json!({"events": events});
            client.call("input", events).expect("the input");
        };
        let pad = json!({"pad_button": {"button": "south", "pressed": true}});
        input(json!([pad, {"cursor": [40, 20]}]));
    };
    serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(cx.input_device(), crate::InputDevice::KeyboardMouse);
    assert!(cx.player.devices.pointing());
}

/// A focus loss lets go of every key and button a client's input held, like the layers' input
/// does, so the next press is one.
#[test]
fn a_focus_loss_lets_go_of_what_input_held() {
    let (mut api, session) = started("Api Input Focus");
    let mut cx = Context::seeded(5);
    let mut stepper = Stepper::default();
    let client = |mut client: Client| {
        let mut input = |events: Value| -> gg_api::Handed {
            client
                .call_as("input", json!({"events": events}))
                .expect("the input")
        };
        let pressed = input(json!([{"key": {"key": "KeyW", "pressed": true}}]));
        let lost = input(json!([{"focused": false}]));
        let again = input(json!([{"key": {"key": "KeyW", "pressed": true}}]));
        (pressed, lost, again)
    };
    let (pressed, lost, again) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(pressed.held, ["KeyW"]);
    assert_eq!(lost, gg_api::Handed::default());
    assert_eq!(again.held, ["KeyW"]);
    assert!(again.already_down.is_empty(), "a press again");
}

/// A held `input` lets go of what it pressed and left down after exactly its ticks.
///
/// This holds even though each frame owes three ticks: the frame before the release runs fewer.
/// Paused, the hold steps its ticks, and a click's, leaving nothing down, only steps them. Each
/// answers the status as it lets go, with whether layers want the cursor grabbed.
#[test]
fn a_held_input_lets_go_after_exactly_its_ticks() {
    let (mut api, session) = started("Api Held Input");
    let mut cx = Context::seeded(5);
    cx.set_cursor_grabbed(true);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    let client = thread::spawn(move || {
        let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
        let events = json!([
            {"key": {"key": "KeyW", "pressed": true}},
            {"key": {"key": "KeyA", "pressed": true}},
            {"key": {"key": "KeyA", "pressed": false}},
            {"button": {"button": "left", "pressed": true}},
        ]);
        let refused = (client.call("input", json!({"events": events, "hold": 0})))
            .expect_err("refused")
            .code;
        let held = json!({"events": events, "hold": 4});
        let running: Status = client.call_as("input", held).expect("held");
        let _: Status = client.call_as("pause", ()).expect("paused");
        let held = json!({"events": events, "hold": 2});
        let paused: Status = client.call_as("input", held).expect("held while paused");
        let click = json!([
            {"button": {"button": "right", "pressed": true}},
            {"button": {"button": "right", "pressed": false}},
        ]);
        let clicked = json!({"events": click, "hold": 3});
        let clicked: Status = client.call_as("input", clicked).expect("a click stepped");
        (refused, running, paused, clicked)
    });
    // Each tick's number, and whether W was down through it.
    let mut ticks = Vec::new();
    let start = Instant::now();
    while !client.is_finished() {
        assert!(start.elapsed() < DEADLINE, "the client never finished");
        api.serve(&mut cx, &mut stack, &mut stepper);
        let tick = |tick: Tick| {
            ticks.push((tick.number, cx.input().key_down(Key::KeyW)));
            true
        };
        stepper.step(Tick::DT * 3, tick, || Duration::ZERO);
        thread::sleep(Duration::from_millis(1));
    }
    let (refused, running, paused, clicked) = client.join().expect("the client didn't panic");
    assert_eq!(refused, "api.bad_params");
    // W was down through the 4 ticks before the first answer and the 2 before the second. No tick
    // runs between the two holds if the pause comes in the frame that answers the first.
    let down: Vec<u64> = (ticks.iter())
        .filter_map(|&(number, down)| down.then_some(number))
        .collect();
    let held = (running.ticks - 4..running.ticks).chain(paused.ticks - 2..paused.ticks);
    assert_eq!(down, held.collect::<Vec<_>>());
    assert!(running.held.is_empty(), "let go of: {:?}", running.held);
    assert!(!running.paused && paused.paused);
    assert_eq!((clicked.ticks, clicked.paused), (paused.ticks + 3, true));
    assert!(running.cursor_grabbed && paused.cursor_grabbed);
    assert!(!cx.input().key_down(Key::KeyW));
    assert!(!cx.input().button_down(MouseButton::Left));
}

/// An `input`'s waits hand each run of events after exactly its ticks.
///
/// This holds even though each frame owes three ticks. A wait of 0 waits for none. An aim moves
/// the cursor to where the view shows its entity or point, as its run is handed. An aim the view
/// doesn't show fails, handing nothing after it, and a hold lets go of what came before. An aim
/// needs `view` and `read`, like `world_to_screen`.
#[test]
fn waits_hand_each_run_after_its_ticks_and_aims_find_their_entity() {
    use std::f32::consts::FRAC_PI_2;

    use gg_core::math::Quat;
    use gg_renderer::Projection;

    let (mut api, session) = started("Api Waits");
    let mut cx = Context::seeded(5);
    let world = cx.world_mut();
    let at = |x, z| Transform {
        translation: DVec3::new(x, 0.0, z),
        ..Transform::IDENTITY
    };
    world.spawn((at(3.0, -10.0), Name("Target".to_owned())));
    world.spawn((at(0.0, 5.0), Name("Behind".to_owned())));
    // Like the cast's test: three across at 10 deep is at (57.5, 25) of the view.
    cx.set_viewpoint(Viewpoint {
        position: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: FRAC_PI_2,
            near: 0.1,
        },
    });
    let view = Viewport {
        origin: [10, 20],
        size: [100, 50],
    };
    cx.extract(&mut Extracted::default(), view);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    let granted = session.clone();
    let client = thread::spawn(move || {
        let mut client = Client::connect(&session, "test", DEADLINE).expect("it connects");
        let events = json!([
            {"key": {"key": "KeyW", "pressed": true}},
            {"wait": 0},
            {"wait": 3},
            {"aim": "Target"},
            {"key": {"key": "KeyD", "pressed": true}},
            {"wait": 2},
            {"key": {"key": "KeyW", "pressed": false}},
            {"aim": [-3.0, 0.0, -10.0]},
        ]);
        let held = json!({"events": events, "hold": 2});
        let waited: Status = client.call_as("input", held).expect("waited");
        let mut refused = |params| client.call("input", params).expect_err("refused").code;
        let key = |key, pressed| json!({"key": {"key": key, "pressed": pressed}});
        let refusals = [
            refused(json!({"events": [{"aim": [3.0, 0.0]}]})),
            refused(json!({"events": [{"wait": 9000}], "hold": 1001})),
            refused(json!({"events": [{"aim": "Nobody"}]})),
            refused(json!({"events": [{"aim": "Behind"}]})),
            refused(json!({"events": [
                key("KeyS", true), {"wait": 1}, {"aim": "Behind"}, key("KeyA", true),
            ], "hold": 1})),
        ];
        let grant = Some(vec!["input".to_owned()]);
        let connected = Client::connect_granted(&granted, "test", grant, DEADLINE);
        let mut player = connected.expect("it connects");
        let aimed = player.call("input", json!({"events": [{"aim": "Target"}]}));
        let ungranted = aimed.expect_err("ungranted").code;
        let alone = player.call("input", json!({"events": [key("KeyE", true)]}));
        (waited, refusals, ungranted, alone.is_ok())
    });
    // Each tick's number, whether W and D were down through it, and the cursor.
    let mut ticks = Vec::new();
    let start = Instant::now();
    while !client.is_finished() {
        assert!(start.elapsed() < DEADLINE, "the client never finished");
        api.serve(&mut cx, &mut stack, &mut stepper);
        let tick = |tick: Tick| {
            let input = cx.input();
            let down = [Key::KeyW, Key::KeyD].map(|key| input.key_down(key));
            ticks.push((tick.number, down, input.cursor()));
            true
        };
        stepper.step(Tick::DT * 3, tick, || Duration::ZERO);
        thread::sleep(Duration::from_millis(1));
    }
    let (waited, refusals, ungranted, alone) = client.join().expect("the client didn't panic");
    let first = ticks
        .iter()
        .find(|(_, [w, _], _)| *w)
        .expect("W went down")
        .0;
    let downs = |key: usize| {
        let down = ticks.iter().filter(|(_, down, _)| down[key]);
        down.map(|&(number, ..)| number - first).collect::<Vec<_>>()
    };
    assert_eq!(downs(0), [0, 1, 2, 3, 4], "W for both waits");
    assert_eq!(
        downs(1),
        [3, 4, 5, 6],
        "D after the first, for the second and the hold"
    );
    assert_eq!(waited.ticks, first + 7);
    let aimed = ticks.iter().find(|&&(number, ..)| number == first + 3);
    let [x, y] = aimed.and_then(|&(.., cursor)| cursor).expect("aimed");
    assert!(
        (x - 67.5).abs() < 1e-9 && (y - 45.0).abs() < 1e-9,
        "{x}, {y}"
    );
    let before = ticks.iter().find(|&&(number, ..)| number == first + 2);
    assert_eq!(before.and_then(|&(.., cursor)| cursor), None, "not yet");
    let pointed = ticks.iter().find(|&&(number, ..)| number == first + 5);
    let [x, y] = pointed
        .and_then(|&(.., cursor)| cursor)
        .expect("aimed at the point");
    assert!(
        (x - 52.5).abs() < 1e-9 && (y - 45.0).abs() < 1e-9,
        "{x}, {y}"
    );
    let unseen = "api.unseen".to_owned();
    let expected = ["api.bad_params", "api.bad_params", "ecs.no_entity"].map(str::to_owned);
    assert_eq!(refusals[..3], expected);
    assert_eq!(refusals[3..], [unseen.clone(), unseen]);
    assert!(!cx.input().key_down(Key::KeyS), "let go of");
    assert!(!cx.input().key_down(Key::KeyA), "not handed");
    assert_eq!((ungranted.as_str(), alone), ("api.ungranted", true));
}

/// What [`Controlled`] does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Run,
    Jump,
    Move,
}

/// Binds actions to keys and a gamepad and keeps each change they give, like a game's layer.
struct Controlled {
    actions: crate::Actions<Act>,
    changes: Rc<std::cell::RefCell<Vec<crate::Change<Act>>>>,
}

impl crate::Layer for Controlled {
    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> std::ops::ControlFlow<()> {
        let changes = &self.changes;
        self.actions
            .event(cx, event, |change| changes.borrow_mut().push(change));
        std::ops::ControlFlow::Continue(())
    }

    fn actions(&self) -> crate::Controls {
        self.actions.controls()
    }
}

/// `actions` lists the bindings as the player has them, and `input` sets an action through those.
/// A way the player unbound goes through another binding that has it.
#[test]
fn actions_are_listed_and_set_as_the_player_bound_them() {
    use crate::{Binding, Direction, Source, Stick};
    use gg_api::{ActionValue, InputEvent};

    let key = |name: &str| gg_api::Source::Key(name.to_owned());
    let mut actions = crate::Actions::default();
    let keys = Binding::Axis {
        negative: Source::Key(Key::KeyA),
        positive: Source::Key(Key::KeyD),
    };
    let stick = Binding::Axis {
        negative: Source::PadStick(Stick::Left, Direction::Left),
        positive: Source::PadStick(Stick::Left, Direction::Right),
    };
    let jump = Binding::Button(Source::Key(Key::Space));
    let bound = actions.bind_all([(Act::Run, keys), (Act::Run, stick), (Act::Jump, jump)]);
    bound.expect("bound");
    let mut stack = Stack::default();
    stack.push_layer(Controlled {
        actions,
        changes: Rc::default(),
    });
    let mut cx = Context::seeded(5);
    stack.attach(&mut cx).expect("attached");
    let listed = |cx: &Context, stack: &Stack| {
        let listed = super::actions::list(cx, stack).actions;
        [listed[0].bindings[0].clone(), listed[1].bindings[0].clone()]
    };
    let made = [vec![key("KeyA"), key("KeyD")], vec![key("Space")]];
    assert_eq!(listed(&cx, &stack), made);
    cx.rebind("Jump", 0, Source::Key(Key::KeyD)).expect("bound");
    let now = [
        vec![key("KeyA"), gg_api::Source::Unbound],
        vec![key("KeyD")],
    ];
    assert_eq!(listed(&cx, &stack), now);

    let pressed = |name: &str, value| {
        let value = Some(ActionValue::Axis(value));
        let events = super::actions::events(&cx, &stack, name, value).expect("set");
        let mut pressed = events.into_iter().filter(|event| match event {
            InputEvent::Key { pressed, .. } => *pressed,
            InputEvent::PadStick { value, .. } => *value != [0.0; 2],
            _ => false,
        });
        (pressed.next().expect("one"), pressed.next())
    };
    let key = |name: &str| InputEvent::Key {
        key: name.to_owned(),
        pressed: true,
        repeat: false,
    };
    assert_eq!(pressed("Jump", 1.0), (key("KeyD"), None));
    assert_eq!(pressed("Run", -1.0), (key("KeyA"), None));
    let right = InputEvent::PadStick {
        pad: 0,
        stick: gg_api::Stick::Left,
        value: [1.0, 0.0],
    };
    assert_eq!(pressed("Run", 1.0), (right, None));
}

/// `actions` lists the layers' actions with their bindings and what they do, and the controls read
/// apart from them.
///
/// `input` sets an action by name through the first binding that gives its value, letting go of
/// the others: keys for -1, 0 and 1, the stick between. A name no layer binds fails, handing
/// nothing, even past a wait. So does a value of another kind, or one that no binding gives. A
/// hold brings a stick back to rest. A gamepad's own events reach the actions too.
#[test]
fn actions_are_listed_and_set_by_name_through_their_bindings() {
    use crate::{Binding, Change, Control, Direction, MouseButton, PadButton, Source, Stick};
    use gg_api::{ActionKind, ActionList, Pointer, Reads};
    use gg_core::math::Vec2;

    let (mut api, session) = started("Api Actions");
    let mut cx = Context::seeded(5);
    let mut stack = Stack::default();
    let mut actions = crate::Actions::default();
    let keys = |negative, positive| Binding::Axis {
        negative: Source::Key(negative),
        positive: Source::Key(positive),
    };
    let stick = |negative, positive| Binding::Axis {
        negative: Source::PadStick(Stick::Left, negative),
        positive: Source::PadStick(Stick::Left, positive),
    };
    let bound = actions.bind_all([
        (Act::Run, keys(Key::KeyA, Key::KeyD)),
        (Act::Run, stick(Direction::Left, Direction::Right)),
        (Act::Jump, Binding::Button(Source::Key(Key::Space))),
        (
            Act::Jump,
            Binding::Button(Source::PadButton(PadButton::South)),
        ),
        (Act::Move, Binding::ARROWS),
    ]);
    bound.expect("each action's bindings are of one kind");
    actions.describe(Act::Jump, "Jumps");
    actions.describe(Act::Run, "Walks");
    actions.describe(Act::Run, "Runs: 1 is 6 units a second");
    let click = Control::Source(Source::Button(MouseButton::Left));
    actions.describe_control(Control::Motion, "Looks: 0.0025 radians a unit");
    actions.describe_control(click, "Fires");
    let changes = Rc::default();
    stack.push_layer(Controlled {
        actions,
        changes: Rc::clone(&changes),
    });
    let mut stepper = Stepper::default();
    let client = |mut client: Client| {
        let listed: ActionList = client.call_as("actions", ()).expect("listed");
        let mut input = |events: Value| client.call("input", json!({"events": events}));
        let action = |name: &str, value: Value| json!({"action": {"name": name, "value": value}});
        let handed = [
            json!([action("Run", json!(1)), {"action": {"name": "Jump"}}]),
            json!([action("Run", json!(-0.5))]),
            json!([action("Jump", json!(0)), {"pad_button": {"button": "south", "pressed": true}}]),
            json!([action("Move", json!([1, 1]))]),
        ];
        for events in handed {
            input(events).expect("handed");
        }
        let refusals = [
            json!([{"key": {"key": "KeyE", "pressed": true}}, {"action": {"name": "Jmp"}}]),
            json!([action("Move", json!([0.5, 0]))]),
            json!([action("Jump", json!(0.5))]),
            json!([action("Run", json!([1, 0]))]),
            json!([{"action": {"name": "Run"}}]),
            json!([{"pad_stick": {"stick": "left", "value": [1, 1]}}]),
            json!([{"pad_trigger": {"trigger": "left", "value": 2}}]),
        ];
        let mut refused: Vec<String> = (refusals.into_iter())
            .map(|events| input(events).expect_err("refused").code)
            .collect();
        let waited = json!({"events": [
            {"key": {"key": "KeyQ", "pressed": true}}, {"wait": 1}, {"action": {"name": "Nope"}},
        ], "hold": 1});
        refused.push(client.call("input", waited).expect_err("refused").code);
        let held = json!({"events": [action("Run", json!(0.25))], "hold": 2});
        let _: Status = client.call_as("input", held).expect("held");
        (listed, refused)
    };
    let (listed, refused) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    let kinds: Vec<(&str, &str, ActionKind, usize)> = (listed.actions.iter())
        .map(|action| {
            let (name, layer) = (action.name.as_str(), action.layer.as_str());
            (name, layer, action.kind, action.bindings.len())
        })
        .collect();
    assert_eq!(
        kinds,
        [
            ("Run", "Controlled", ActionKind::Axis, 2),
            ("Jump", "Controlled", ActionKind::Button, 2),
            ("Move", "Controlled", ActionKind::Axis2, 1),
        ]
    );
    let stick = |toward| gg_api::Source::PadStick(gg_api::Stick::Left, toward);
    assert_eq!(
        listed.actions[0].bindings[1],
        [
            stick(gg_api::Direction::Left),
            stick(gg_api::Direction::Right)
        ]
    );
    let south = gg_api::Source::PadButton(gg_api::PadButton::South);
    let space = gg_api::Source::Key("Space".to_owned());
    assert_eq!(listed.actions[1].bindings, [[space], [south]]);
    // What was said last, by action; none for Move.
    let does: Vec<Option<&str>> = (listed.actions.iter())
        .map(|action| action.does.as_deref())
        .collect();
    assert_eq!(
        does,
        [Some("Runs: 1 is 6 units a second"), Some("Jumps"), None]
    );
    let left = gg_api::Source::Button(gg_api::Button::Left);
    let controls: Vec<(&str, &Reads, &str)> = (listed.controls.iter())
        .map(|c| (c.layer.as_str(), &c.reads, c.does.as_str()))
        .collect();
    assert_eq!(
        controls,
        [
            (
                "Controlled",
                &Reads::Pointer(Pointer::Motion),
                "Looks: 0.0025 radians a unit"
            ),
            ("Controlled", &Reads::Source(left), "Fires"),
        ]
    );
    assert_eq!(refused[0], "api.no_action");
    assert_eq!(refused[1..7], ["api.bad_params"; 6]);
    assert_eq!(refused[7], "api.no_action");
    assert!(!cx.input().key_down(Key::KeyE) && !cx.input().key_down(Key::KeyQ));
    let diagonal = Vec2::ONE.clamp_length_max(1.0);
    assert_eq!(
        *changes.borrow(),
        [
            Change::Axis(Act::Run, 1.0),
            Change::Pressed(Act::Jump),
            // D let go of, then the stick.
            Change::Axis(Act::Run, 0.0),
            Change::Axis(Act::Run, -0.5),
            Change::Released(Act::Jump),
            Change::Pressed(Act::Jump),
            Change::Axis2(Act::Move, Vec2::X),
            Change::Axis2(Act::Move, diagonal),
            Change::Axis(Act::Run, 0.25),
            Change::Axis(Act::Run, 0.0),
        ]
    );
}

/// A point lists the pointer as its source, and `input` sets it by aiming the cursor at it, as an
/// aim does. A value that isn't a point is refused.
#[test]
fn a_point_is_listed_and_set_by_aiming_at_it() {
    use std::f32::consts::FRAC_PI_2;

    use gg_api::{ActionKind, ActionValue, Aimed, InputEvent};
    use gg_core::math::Quat;
    use gg_renderer::Projection;

    use super::parse::WorldToScreenTarget;

    let mut cx = Context::seeded(5);
    let mut stack = Stack::default();
    let mut actions = crate::Actions::default();
    actions
        .bind(Act::Move, crate::Binding::Pointer)
        .expect("bound");
    stack.push_layer(Controlled {
        actions,
        changes: Rc::default(),
    });
    let listed = super::actions::list(&cx, &stack);
    assert_eq!(listed.actions[0].kind, ActionKind::Point);
    assert_eq!(listed.actions[0].bindings, [[gg_api::Source::Pointer]]);
    let at = Some(ActionValue::Axis2([3.5, -4.5]));
    let handed = super::actions::events(&cx, &stack, "Move", at).expect("handed");
    assert_eq!(handed, [InputEvent::Aim(Aimed::Point([3.5, -4.5, 0.0]))]);
    let one = Some(ActionValue::Axis(1.0));
    let refused = super::actions::events(&cx, &stack, "Move", one).expect_err("not a point");
    assert_eq!(refused.code, "api.bad_params");
    // Handed, the point's aim moves the cursor to where the view shows the point.
    cx.set_viewpoint(Viewpoint {
        position: DVec3::new(0.0, 0.0, 10.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: FRAC_PI_2,
            near: 0.1,
        },
    });
    let view = Viewport {
        origin: [10, 20],
        size: [100, 50],
    };
    cx.extract(&mut Extracted::default(), view);
    let point = WorldToScreenTarget::Point([3.5, -4.5, 0.0]);
    let shown = super::view::world_to_screen(&cx, point).expect("projected");
    let mut handed = Vec::new();
    let action = InputEvent::Action {
        name: "Move".to_owned(),
        value: at,
    };
    let grant = Grant::all();
    super::hand(&mut cx, &mut stack, &[action], &mut handed, Some(&grant)).expect("handed");
    assert_eq!(handed, [InputEvent::Cursor(shown.at.expect("in view"))]);
}

/// Hands its UI each event and keeps the buttons it pressed, like a game's menu.
struct Menu {
    ui: crate::GameUi,
    pressed: Rc<std::cell::RefCell<Vec<String>>>,
}

impl crate::Layer for Menu {
    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> std::ops::ControlFlow<()> {
        if let Some(crate::UiEvent::Pressed(name)) = self.ui.event(cx, event) {
            self.pressed.borrow_mut().push(name.to_string());
        }
        std::ops::ControlFlow::Continue(())
    }
}

/// `press` clicks a UI's button or widget by name, answering what the UIs gave their layers.
///
/// With `ticks`, it steps after the click. It refuses, clicking nothing, what a click wouldn't
/// press.
#[test]
fn a_press_clicks_a_ui_node_by_name_and_says_what_the_ui_gave() {
    let scratch = Scratch::new("api-press");
    fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("menu.ui");
    let file = r#"
        data { locked: true; more: false }
        style wide { width: 400; height: 80 }
        column {
            gap: 20
            stack {
                button behind { style: wide }
                button play { style: wide }
            }
            button quit { style: wide; disabled: {locked} }
            button gone { style: wide; show: {more} }
            toggle sound "SOUND" { style: wide }
            text title "TITLE"
        }
    "#;
    fs::write(&path, file).expect("written");
    let (mut api, session) = started("Api Press");
    let mut cx = Context::seeded(5);
    let ui = cx.add_ui("menu", &path).expect("added");
    let twin = cx.add_ui("twin", &path).expect("added");
    // Of the same file, never drawn.
    cx.add_ui("pause", &path).expect("added");
    let pressed = Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut stack = Stack::default();
    stack.push_layer(Menu {
        ui,
        pressed: pressed.clone(),
    });
    let view = Viewport {
        origin: [0, 0],
        size: [1920, 1080],
    };
    let mut stepper = Stepper::default();
    let client = |mut client: Client| {
        let refused = [
            json!({"node": "play"}),
            json!({"node": "play", "ui": "nope"}),
            json!({"node": "nope"}),
            json!({"node": "title", "ui": "menu"}),
            json!({"node": "play", "ui": "pause"}),
            json!({"node": "gone", "ui": "menu"}),
            json!({"node": "quit", "ui": "menu"}),
            json!({"node": "behind", "ui": "menu"}),
        ];
        let refused = refused.map(|params| client.call("press", params).expect_err("refused").code);
        let press =
            |client: &mut Client, params: Value| client.call_as::<gg_api::Pressed>("press", params);
        let play = press(&mut client, json!({"node": "play", "ui": "menu"})).expect("pressed");
        let sound = press(&mut client, json!({"node": "sound", "ui": "menu"})).expect("flipped");
        let paused: Status = client.call_as("pause", ()).expect("paused");
        let stepped = json!({"node": "play", "ui": "menu", "ticks": 2});
        let stepped = press(&mut client, stepped).expect("pressed and stepped");
        (refused, play, sound, paused, stepped)
    };
    let (refused, play, sound, paused, stepped) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, cx, _| {
            ui.draw(cx);
            twin.draw(cx);
            cx.extract(&mut Extracted::default(), view);
        },
    );
    let codes = [
        "ui.ambiguous_node",
        "ui.no_ui",
        "ui.no_node",
        "ui.wrong_kind",
        "ui.no_input",
        "ui.hidden",
        "ui.disabled",
        "ui.covered",
    ];
    assert_eq!(refused, codes);
    assert_eq!((play.ui.as_str(), play.node.as_str()), ("menu", "play"));
    // The top of a column of three 80-unit controls 20 apart and a text, centered in the view.
    assert_eq!(play.at[0], 960.0);
    let given = |pressed: &gg_api::Pressed| {
        let events = pressed.events.iter();
        events
            .map(|event| (event.kind, event.node.clone(), event.value))
            .collect::<Vec<_>>()
    };
    let named = |name: &str| Some(name.to_owned());
    let focused = (gg_api::UiEventKind::Focused, named("play"), None);
    let clicked = (gg_api::UiEventKind::Pressed, named("play"), None);
    assert_eq!(given(&play), [focused.clone(), clicked.clone()]);
    assert!(play.events.iter().all(|event| event.ui == "menu"));
    let flipped = (
        gg_api::UiEventKind::Changed,
        named("sound"),
        Some(gg_api::UiValue::On(true)),
    );
    assert_eq!(given(&sound).last(), Some(&flipped));
    // The cursor comes back from the toggle, and the press steps its ticks.
    assert_eq!(given(&stepped), [focused, clicked]);
    assert_eq!(stepped.ticks, paused.ticks + 2);
    assert_eq!(*pressed.borrow(), ["play", "play"]);
}

/// `press` works each kind of control as rows of settings have them, with a label, in a list that
/// scrolls. What an open drop-down keeps a click from is refused until it's closed.
#[test]
fn a_press_works_every_control_in_a_scroll_and_round_an_open_drop_down() {
    let scratch = Scratch::new("api-press-widgets");
    fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("settings.ui");
    let file = r#"
        data { size: 1.0; rows: [ { key: a, label: "First" }, { key: b, label: "Second" } ] }
        style row { width: 800; height: 100 }
        scroll list { width: 800; height: 620
            toggle sync { style: row; text "Sync" { width: fill } }
            stepper quality { style: row; options: ["Low", "Mid", "High"]
                text "Quality" { width: fill } }
            stepper size { style: row; text: "{size:%}"; text "Size" { width: fill } }
            slider volume { style: row }
            dropdown lang { style: row; options: ["A", "B"]; text "Language" { width: fill } }
            field name { style: row }
            for row in rows { button row "{row.label}" { style: row } }
        }
    "#;
    fs::write(&path, file).expect("written");
    let (mut api, session) = started("Api Press Widgets");
    let mut cx = Context::seeded(5);
    // A page of the same names that doesn't show leaves no doubt which is meant.
    let hidden = cx.add_ui("hidden", &path).expect("added");
    hidden.show(&mut cx, false);
    let ui = cx.add_ui("settings", &path).expect("added");
    let mut stack = Stack::default();
    stack.push_layer(Menu {
        ui,
        pressed: Rc::default(),
    });
    let view = Viewport {
        origin: [0, 0],
        size: [1920, 1080],
    };
    /// What pressing `node` gave, or the code it's refused with.
    fn press(client: &mut Client, node: &str) -> String {
        let pressed = client.call_as::<gg_api::Pressed>("press", json!({"node": node}));
        let events = match pressed {
            Ok(pressed) => pressed.events,
            Err(failure) => return failure.code,
        };
        let given = events.iter().map(|event| {
            assert_eq!(
                (&*event.ui, event.node.as_deref()),
                ("settings", Some(node))
            );
            let kind = format!("{:?}", event.kind);
            match (event.value, event.by) {
                (Some(value), _) => format!("{kind} {value:?}"),
                (_, Some(by)) => format!("{kind} {by}"),
                _ => kind,
            }
        });
        given.collect::<Vec<_>>().join(", ")
    }
    let client = |mut client: Client| {
        for (node, gives) in [
            ("sync", "Focused, Changed On(true)"),
            // Its middle is its label's.
            ("quality", "Focused, Changed Choice(1)"),
            ("quality", "Changed Choice(2)"),
            ("size", "Focused, Stepped 1"),
            ("volume", "Focused, Changed Number(0.5)"),
            ("name", "Focused"),
            // Half of it shows at the list's end.
            ("row:a", "Focused, Pressed"),
            ("row:b", "ui.hidden"),
            ("lang", "Focused"),
            ("sync", "ui.covered"),
            ("lang", ""),
            ("sync", "Focused, Changed On(false)"),
        ] {
            assert_eq!(press(&mut client, node), gives, "{node}");
        }
        let wheel = json!({"events": [{"cursor": [960, 500]}, {"scroll": {"lines": [0, -20]}}]});
        client.call("input", wheel).expect("scrolled");
        for _ in 0..60 {
            client.call("status", Value::Null).expect("a frame");
        }
        assert_eq!(press(&mut client, "row:b"), "Focused, Pressed");
        assert_eq!(press(&mut client, "sync"), "ui.hidden");
        client.call_as::<gg_api::UiList>("ui", Value::Null)
    };
    let listed = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut Stepper::default(),
        session,
        client,
        |_, cx, _| {
            Stack::default().repeat_ui(cx, Duration::from_millis(50));
            hidden.draw(cx);
            ui.draw(cx);
            cx.extract(&mut Extracted::default(), view);
        },
    );
    let listed = listed.expect("the UIs");
    let [gone, shown] = &listed.uis[..] else {
        panic!("two UIs: {listed:?}");
    };
    assert_eq!(
        (gone.showing, gone.drawn, gone.nodes.len()),
        (false, false, 0)
    );
    assert_eq!(gone.data["size"], 1);
    assert!(shown.showing && shown.drawn);
    let nodes = &shown.nodes;
    let focused: Vec<_> = (nodes.iter())
        .filter(|node| node.focused)
        .map(|node| node.name.as_deref())
        .collect();
    assert_eq!(focused, [Some("row:b")]);
}

/// The view publishes to memory the client made.
///
/// The next frame back takes the memory to the render thread with what paces frames by it. A name
/// that opens no memory is refused, leaving publishing as it was. `null` stops publishing.
#[test]
fn the_view_is_published_to_the_memory_a_client_names() {
    let (mut api, session) = started("Api View");
    let mut cx = Context::seeded(6);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let client = |mut client: Client| {
        let reader = gg_api::view::Reader::create(8, 4).expect("memory for the view");
        let memory = json!({"memory": reader.name()});
        client
            .call("view", memory.clone())
            .expect("the view published");
        // Again: no change, not a second writer.
        client
            .call("view", memory)
            .expect("the view published still");
        let missing = json!({"memory": "gg-view-0-4294967295"});
        let refused = client.call("view", missing).expect_err("no such memory");
        (client, reader, refused.code)
    };
    let back = |api: &mut Api, cx: &mut Context, stepper: &Stepper| {
        api.frame_back(&mut frame, cx, stepper);
    };
    let (viewer, mut reader, refused) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session.clone(),
        client,
        back,
    );
    assert_eq!(refused, "api.view");
    let publish = frame.dev.publish.as_ref().expect("the view published");
    assert_eq!(publish.writer.asked(), Some([8, 4]));
    // So the client lists the assets again only once they change.
    let changes = reader.asset_changes();
    assert!(
        changes.is_some(),
        "the frame back says how often the assets changed"
    );
    assert_eq!(
        api.handing(),
        Some(1),
        "the frame handed off next publishes first"
    );
    // So the client shows how the game runs without asking.
    let seen = gg_api::Viewpoint {
        position: [0.0; 3],
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Orthographic {
            height: 2.0,
            near: -1.0,
            far: 1.0,
        },
    };
    let publish = frame.dev.publish.as_mut().expect("the view published");
    let published = (publish.writer).publish([8, 4], 0, SystemTime::now(), seen, 0, |_| {});
    published.expect("a frame");
    let run = reader.take().and_then(|frame| frame.run);
    let expected = gg_api::view::Run {
        frame: api.shared.frames.load(Ordering::Relaxed),
        paused: stepper.paused(),
        stopped: stepper.stopped(),
    };
    assert!(expected.frame > 0, "counted from 1");
    assert_eq!(run, Some(expected), "the frame says how the game runs");
    let client = |mut client: Client| {
        client
            .call("view", Value::Null)
            .expect("publishing stopped");
    };
    let back = |api: &mut Api, cx: &mut Context, stepper: &Stepper| {
        api.frame_back(&mut frame, cx, stepper);
    };
    serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        back,
    );
    assert!(frame.dev.publish.is_none());
    assert_eq!(api.handing(), None);
    drop((viewer, reader));
}

/// What [`clients_set_the_viewport_part_by_part_the_last_setter_winning`]'s clients get.
struct Viewports {
    read: ViewportState,
    set: ViewportState,
    again: ViewportState,
    theirs: ViewportState,
    given_back: ViewportState,
    run: u64,
}

/// Clients set the viewport part by part.
///
/// A part stays until a client sets it again: the last setter wins. `null` gives the part back to
/// the game. A `viewport` changing no value or setter counts no revision. Frames get the viewport
/// as answered.
#[test]
fn clients_set_the_viewport_part_by_part_the_last_setter_winning() {
    let (mut api, session) = started("Api Viewports");
    let mut cx = Context::seeded(8);
    let mut stepper = Stepper::default();
    let other = session.clone();
    let client = move |mut client: Client| {
        let mut them = Client::connect(&other, "other", DEADLINE).expect("it connects");
        let viewpoint = json!({"position": [0, 0, 5], "rotation": [0, 0, 0, 2],
            "projection": {"Orthographic": {"height": 4, "near": -1, "far": 1}}});
        let set = |client: &mut Client, params: Value| {
            client
                .call_as::<ViewportState>("viewport", params)
                .expect("the viewport")
        };
        Viewports {
            read: set(&mut client, Value::Null),
            set: set(&mut client, json!({"viewpoint": viewpoint, "grid": "xz"})),
            again: set(&mut client, json!({"grid": "xz"})),
            theirs: set(
                &mut them,
                json!({"grid": "xy", "colliders": true, "max_fps": 30}),
            ),
            given_back: set(&mut client, json!({"viewpoint": null, "colliders": null})),
            run: (client.call_as::<LogEvents>("logs", json!({"last": 0})))
                .expect("the logs")
                .run,
        }
    };
    let viewports = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    let by = |name: &str| Some(name.to_owned());
    assert_eq!(
        (viewports.read.by, viewports.read.revision),
        (By::default(), 0)
    );
    assert_eq!(
        viewports.read.run, viewports.run,
        "the run's number, as `logs` gives it"
    );
    assert_eq!(viewports.read.seen, None, "before a frame drew");
    let viewpoint = gg_api::Viewpoint {
        position: [0.0, 0.0, 5.0],
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Orthographic {
            height: 4.0,
            near: -1.0,
            far: 1.0,
        },
    };
    let set = &viewports.set;
    assert_eq!(set.viewpoint, Some(viewpoint), "its rotation normalized");
    assert_eq!((set.grid, set.colliders), (Some(gg_api::Plane::Xz), None));
    let mine = By {
        viewpoint: by("test"),
        grid: by("test"),
        ..By::default()
    };
    assert_eq!((&set.by, set.revision), (&mine, 1));
    assert_eq!(
        viewports.again, viewports.set,
        "nothing changed, nor counted"
    );
    let theirs = &viewports.theirs;
    assert_eq!(
        (theirs.viewpoint, theirs.grid),
        (Some(viewpoint), Some(gg_api::Plane::Xy))
    );
    let both = By {
        viewpoint: by("test"),
        grid: by("other"),
        colliders: by("other"),
        max_fps: by("other"),
        ..By::default()
    };
    assert_eq!(
        (
            &theirs.by,
            theirs.colliders,
            theirs.max_fps,
            theirs.revision
        ),
        (&both, Some(true), NonZeroU32::new(30), 2)
    );
    let back = &viewports.given_back;
    assert_eq!(
        (back.viewpoint, back.grid, back.colliders),
        (None, Some(gg_api::Plane::Xy), None)
    );
    let left = By {
        grid: by("other"),
        max_fps: by("other"),
        ..By::default()
    };
    assert_eq!((&back.by, back.revision), (&left, 3));
    let set = &cx.dev.viewport;
    assert_eq!(
        (set.viewpoint, set.grid, set.colliders, set.max_fps),
        (None, Some(Plane::XY), None, NonZeroU32::new(30))
    );
    assert_eq!(set.revision, 3);
}

/// A viewport's render scale, from the least to 1, replaces the game's own while set.
///
/// `null` gives it back. A scale outside that range is refused, leaving the viewport as it was.
/// Frames get the scale as answered.
#[test]
fn a_viewports_render_scale_replaces_the_games_own_until_given_back() {
    for scale in [json!(gg_renderer::MIN_RENDER_SCALE), json!(0.5), json!(1)] {
        let params = json!({ "render_scale": scale });
        let request = Request {
            id: 1,
            method: "viewport".to_owned(),
            params,
            key: None,
            again: false,
        };
        let parsed = parse(&request).expect("a scale in range");
        let Call::Viewport(settings) = parsed else {
            panic!("a viewport");
        };
        assert!(matches!(settings.render_scale, Some(Some(_))), "{scale}");
    }
    let (mut api, session) = started("Api Viewport Render Scale");
    let mut cx = Context::seeded(8);
    let mut stepper = Stepper::default();
    let client = |mut client: Client| {
        let mut ask = |params: Value| {
            (client.call_as::<ViewportState>("viewport", params)).expect("the viewport")
        };
        let set = ask(json!({"render_scale": 0.5}));
        let again = ask(json!({"render_scale": 0.5}));
        let refused = client.call("viewport", json!({"render_scale": 2}));
        let after = client.call_as::<ViewportState>("viewport", Value::Null);
        let given_back = client.call_as::<ViewportState>("viewport", json!({"render_scale": null}));
        let given_back = given_back.expect("given back");
        (
            set,
            again,
            refused.err(),
            after.expect("a read"),
            given_back,
        )
    };
    let (set, again, refused, after, given_back) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    let test = Some("test".to_owned());
    assert_eq!(set.render_scale, Some(0.5));
    assert_eq!((&set.by.render_scale, set.revision), (&test, 1));
    assert_eq!(again, set, "nothing changed, nor counted");
    assert_eq!(refused.expect("refused").code, "api.bad_params");
    assert_eq!(after, set, "the viewport as it was");
    let (scale, by) = (given_back.render_scale, &given_back.by.render_scale);
    assert_eq!((scale, by, given_back.revision), (None, &None, 2));
    assert_eq!(
        (cx.dev.viewport.render_scale, cx.dev.viewport.revision),
        (None, 2)
    );
}

/// `overlays` turns debug overlays on and off by name, in any case.
///
/// It answers each with the Render menu's choices. A name no overlay has waits. A name both on and
/// off is refused, leaving the overlays as they were.
#[test]
fn overlays_turn_on_and_off_by_name_and_answer_each() {
    let (mut api, session) = started("Api Overlays");
    let mut cx = Context::seeded(8);
    cx.dev.overlays.engine = true;
    let mut stepper = Stepper::default();
    let client = |mut client: Client| {
        let asked = json!({"on": ["fps", "Enemy_aim"], "view_mode": "normal", "skip": ["fog"]});
        let set = client.call_as::<gg_api::Overlaid>("overlays", asked);
        let refused = client.call("overlays", json!({"on": ["fps"], "off": ["FPS"]}));
        let read = client.call_as::<gg_api::Overlaid>("overlays", Value::Null);
        (set.expect("set"), refused.err(), read.expect("read"))
    };
    let (set, refused, read) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    let on = set.overlays.iter().filter(|overlay| overlay.on);
    assert_eq!(
        on.map(|overlay| &overlay.name[..]).collect::<Vec<_>>(),
        ["FPS"]
    );
    assert_eq!(set.waiting, ["Enemy_aim"]);
    assert_eq!(set.view_mode, Some(gg_api::ViewMode::Normal));
    assert_eq!(set.skip, [gg_api::Pass::Fog]);
    assert!(!set.bar);
    assert_eq!(refused.expect("refused").code, "api.bad_params");
    assert_eq!(read, set, "the overlays as they were");
    assert!(
        cx.dev.overlays.asked("enemy aim"),
        "the game's, once it asks"
    );
}

/// A viewport's left-out passes are a set.
///
/// Any order or repeats answer once each in [`gg_api::Pass::ALL`]'s order, and the same set again
/// is no revision. An empty list gives the part back, like `null`. Frames get the set as answered.
#[test]
fn the_passes_a_viewport_leaves_out_are_a_set() {
    use gg_api::Pass;

    let (mut api, session) = started("Api Viewport Skips");
    let mut cx = Context::seeded(8);
    let mut stepper = Stepper::default();
    let client = |mut client: Client| {
        let mut ask = |params: Value| {
            (client.call_as::<ViewportState>("viewport", params)).expect("the viewport")
        };
        [
            ask(json!({"skip": ["shadows", "reflections", "shadows"]})),
            ask(json!({"skip": ["reflections", "shadows"]})),
            ask(json!({"skip": []})),
            ask(json!({"skip": ["fog"]})),
        ]
    };
    let [set, again, emptied, fog] = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    let test = Some("test".to_owned());
    assert_eq!(set.skip, Some(vec![Pass::Reflections, Pass::Shadows]));
    assert_eq!((&set.by.skip, set.revision), (&test, 1));
    assert_eq!(again, set, "the same set, nor counted");
    assert_eq!(
        (&emptied.skip, &emptied.by.skip),
        (&None, &None),
        "given back"
    );
    assert_eq!(emptied.revision, 2);
    assert_eq!((fog.skip, fog.revision), (Some(vec![Pass::Fog]), 3));
    assert_eq!(
        (&cx.dev.viewport.skip, cx.dev.viewport.revision),
        (&vec![Pass::Fog], 3)
    );
}

/// The viewport draws as a layer that set it would.
///
/// Its viewpoint and outline replace a layer's, and its colliders' outlines replace the game's. Its
/// grid draws before the world. Layers' own calls still say they set. A bare frame draws as the
/// layers set.
#[test]
fn the_viewport_draws_over_what_the_layers_set_but_in_a_bare_frame() {
    let (mut api, session) = started("Api Viewport Draws");
    // A sprite with a collider: over the grid, under the colliders' outlines.
    let world = |seed| {
        let mut cx = Context::seeded(seed);
        let shown = (
            Transform::IDENTITY,
            Sprite::default(),
            BoxCollider2D::default(),
        );
        let hero = cx.world_mut().spawn(shown);
        let id = cx.world().id(hero).expect("alive");
        (cx, id)
    };
    let (mut cx, hero) = world(9);
    let view = Viewport {
        origin: [0, 0],
        size: [64, 32],
    };
    cx.extract(&mut Extracted::default(), view);
    let mut stepper = Stepper::default();
    let wanted = gg_api::Viewpoint {
        position: [1.0, 2.0, 10.0],
        rotation: [0.0, 0.0, 0.0, 1.0],
        projection: gg_api::Projection::Perspective {
            fov: 1.0,
            near: 0.1,
        },
    };
    let viewport = json!({
        "viewpoint": wanted,
        "outline": {"ids": [hero.to_string()], "color": [1, 0.5, 0, 1], "width": 3},
        "grid": "xy",
        "colliders": true,
        "view_mode": {"image": "view depth"},
    });
    let client = move |mut client: Client| {
        client
            .call_as::<ViewportState>("viewport", viewport)
            .expect("the viewport");
    };
    serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
    // What the layers set this frame.
    let theirs = Viewpoint::default();
    let set = |cx: &mut Context| {
        cx.set_viewpoint(theirs);
        cx.outline(hero, Vec4::ONE, 1.0);
    };
    let drawn = |cx: &mut Context| {
        cx.draw_world(1.0, 0.0, 0);
        let mut frame = Extracted::default();
        cx.extract(&mut frame, view);
        frame
    };
    set(&mut cx);
    let frame = drawn(&mut cx);
    // Like a layer that set the viewport's parts itself.
    let viewpoint = engine_viewpoint(&wanted);
    let (mut twin, _) = world(9);
    twin.extract(&mut Extracted::default(), view);
    twin.set_viewpoint(viewpoint);
    twin.outline(hero, Vec4::new(1.0, 0.5, 0.0, 1.0), 3.0);
    twin.draw_grid(&viewpoint, Plane::XY);
    twin.set_colliders_shown(true);
    let expected = drawn(&mut twin);
    assert_eq!(frame.draws, expected.draws);
    assert_eq!(
        (frame.viewpoint, frame.outline),
        (viewpoint, expected.outline)
    );
    assert_eq!(
        (frame.dev.viewport_revision, cx.dev.viewport.seen),
        (1, Some(viewpoint))
    );
    assert!(!cx.colliders_shown(), "as the layers set");
    // From the viewport's viewpoint, whose exposure adapts separately.
    assert!(frame.from_viewport && !expected.from_viewport);
    let depth = ViewMode::Image("view depth".into());
    assert_eq!(
        frame.dev.view_mode,
        Some(depth.clone()),
        "the viewport's view mode"
    );
    // What a riding capture shows instead of the viewport's view mode.
    let rough = ViewMode::Shading(gg_renderer::Channel::Roughness);
    cx.dev.viewport.captured = Some(rough.clone());
    set(&mut cx);
    assert_eq!(
        drawn(&mut cx).dev.view_mode,
        Some(rough.clone()),
        "what the capture shows"
    );
    cx.dev.viewport.captured = None;
    // Bare, as only the layers set.
    cx.dev.viewport.bare = true;
    set(&mut cx);
    let frame = drawn(&mut cx);
    // The twin that drew as the viewport did, which added its shaders in the same order.
    twin.set_colliders_shown(false);
    set(&mut twin);
    let expected = drawn(&mut twin);
    assert_eq!(frame.draws, expected.draws);
    assert_eq!((frame.viewpoint, frame.outline), (theirs, expected.outline));
    assert!(!frame.from_viewport, "a bare frame is the game's own view");
    assert_eq!(
        frame.dev.view_mode, None,
        "without the viewport's view mode"
    );
    // Bare, but showing what a capture of the game's own view asks.
    cx.dev.viewport.captured = Some(rough.clone());
    set(&mut cx);
    assert_eq!(
        drawn(&mut cx).dev.view_mode,
        Some(rough),
        "what the capture shows"
    );
}

/// Play and a camera override both take effect before another frame can show them.
#[test]
fn the_observed_frame_keeps_the_world_and_camera_it_drew() {
    use gg_api::FrameCamera;

    let (mut api, _) = started("Api Frame Identity");
    let mut cx = Context::seeded(9);
    let stepper = Stepper::default();
    let mut frame = Extracted::default();
    let view = Viewport {
        origin: [0, 0],
        size: [64, 32],
    };
    let hand = |api: &mut Api, cx: &mut Context, frame: &mut Extracted| {
        cx.draw_world(0.25, 0.0, 7);
        api.frame_back(frame, cx, &stepper);
        cx.extract(frame, view);
        api.drawn(cx).expect("a frame")
    };
    api.serve_first(&cx);
    assert_eq!(api.drawn(&cx), None);
    let first = hand(&mut api, &mut cx, &mut frame);
    assert_eq!((first.frame, first.ticks, first.alpha), (1, 7, 0.25));
    assert_eq!(
        (first.source, first.size),
        (FrameCamera::Game, Some(view.size))
    );
    let mut wanted = first.viewpoint.expect("a finite camera");
    wanted.position[0] += 1_000.0;
    let settings = gg_api::ViewportSettings {
        viewpoint: Some(Some(wanted)),
        ..gg_api::ViewportSettings::default()
    };
    api.set_viewport(&mut cx, settings, "editor");
    Stack::default().play(&mut cx, 7);
    assert_eq!(api.drawn(&cx).as_ref(), Some(&first));

    let next = hand(&mut api, &mut cx, &mut frame);
    assert_ne!(next.generation, first.generation);
    assert_ne!(next.revision, first.revision);
    assert_eq!((next.source, next.viewport), (FrameCamera::Viewport, 1));
    assert_eq!(next.viewpoint, Some(wanted));
    cx.dev.viewport.bare = true;
    let own = hand(&mut api, &mut cx, &mut frame);
    assert_eq!(own.source, FrameCamera::Own);
    assert_eq!(own.viewpoint, first.viewpoint);
    assert_eq!(own.revision, next.revision);
}

/// A viewport's outline of several entity IDs draws the frame's outline over each subtree once,
/// sorted. A non-entity ID is refused, leaving the viewport. No IDs outline nothing.
#[test]
fn the_viewports_outline_covers_the_subtree_of_each_entity() {
    let (mut api, session) = started("Api Viewport Outlines");
    let mut cx = Context::seeded(11);
    let view = Viewport {
        origin: [0, 0],
        size: [64, 32],
    };
    let [a, under_a, b, other] = [(); 4].map(|()| cx.world_mut().spawn(Transform::IDENTITY));
    cx.world_mut().set_parent(under_a, Some(a)).expect("alive");
    let [a_id, under_id, b_id, other_id] =
        [a, under_a, b, other].map(|entity| cx.world().id(entity).expect("alive"));
    let mut stepper = Stepper::default();
    let mut set = |cx: &mut Context, params: Value| {
        let client = move |mut client: Client| client.call("viewport", params).is_ok();
        let (api, session) = (&mut api, session.clone());
        serving(
            api,
            cx,
            &mut Stack::default(),
            &mut stepper,
            session,
            client,
            |_, _, _| {},
        )
    };
    let drawn = |cx: &mut Context| {
        let mut frame = Extracted::default();
        cx.extract(&mut frame, view);
        (frame.outline, frame.outline_ids)
    };
    let wanted = [b_id, under_id, a_id].map(|id| id.to_string());
    let params = json!({"outline": {"ids": wanted, "color": [1, 0.5, 0, 1], "width": 3}});
    assert!(set(&mut cx, params), "an outline of IDs");
    let orange = Vec4::new(1.0, 0.5, 0.0, 1.0);
    let mut want = vec![a_id.get(), under_id.get(), b_id.get()];
    want.sort_unstable();
    assert_eq!(drawn(&mut cx), (Some((orange, 3.0)), want.clone()));
    assert_ne!(other_id, a_id, "an entity left out");

    let refused = json!({"outline": {"ids": [b_id.to_string(), "nope"], "color": [1, 1, 1, 1],
        "width": 1}});
    assert!(!set(&mut cx, refused), "an ID that doesn't parse");
    assert_eq!(drawn(&mut cx), (Some((orange, 3.0)), want), "as it was");

    let none = json!({"outline": {"ids": [], "color": [1, 0, 0, 1], "width": 2}});
    assert!(set(&mut cx, none), "no IDs");
    let red = Vec4::new(1.0, 0.0, 0.0, 1.0);
    assert_eq!(drawn(&mut cx), (Some((red, 2.0)), vec![]));
}

/// Each capture rides with a frame of its kind.
///
/// - Captures of the game's own view ride with a bare frame, which isn't published, paced for, or
///   asking a client's pick.
/// - Captures of the view as shown ride with a non-bare frame.
/// - Captures of a part of shading ride with a frame showing it, also not published or paced for.
///
/// Captures asked together go oldest first, each with a frame of its kind.
#[test]
fn captures_ride_with_frames_of_their_kind_and_bare_ones_go_unpublished() {
    let (mut api, session) = started("Api Bare Captures");
    let mut cx = Context::seeded(10);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let client = |mut client: Client| {
        let reader = gg_api::view::Reader::create(8, 4).expect("memory for the view");
        let memory = json!({"memory": reader.name()});
        client.call("view", memory).expect("the view published");
        (client, reader)
    };
    let back = |api: &mut Api, cx: &mut Context, stepper: &Stepper| {
        api.frame_back(&mut frame, cx, stepper);
    };
    let (_viewer, reader) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        back,
    );
    let dir = Scratch::new("api-bare-capture");
    fs::create_dir_all(&dir.0).expect("a directory");
    let (to, answers) = mpsc::channel();
    let rough = ViewMode::Shading(gg_renderer::Channel::Roughness);
    for (id, own, view_mode) in [(1, true, None), (2, false, None), (3, false, Some(rough))] {
        api.asked.push(Capturing {
            connection: 1,
            probe: None,
            reply: reply(id, &to),
            path: Some(dir.0.join(format!("{id}.png"))),
            at: None,
            own,
            view_mode,
            rect: None,
            most_side: None,
            light: false,
            paths: None,
            most_taken: 0,
            since: Instant::now(),
        });
    }
    api.picks.push(Picking {
        sample: None,
        at: [0.0, 0.0],
        within: None,
        ticket: None,
        named: true,
        reply: reply(4, &to),
    });
    // Each frame: bare, shows a part of shading, rides with captures, published, paced for, asked
    // the pick.
    let mut frames = Vec::new();
    for _ in 0..7 {
        api.serve(&mut cx, &mut Stack::default(), &mut stepper);
        let (bare, shows) = (cx.dev.viewport.bare, cx.dev.viewport.for_frame().is_some());
        let asked = api.picks[0].ticket.is_some();
        api.frame_back(&mut frame, &cx, &stepper);
        let skip = frame.dev.publish.as_ref().expect("published").skip;
        let paced = api.handing().is_some();
        frames.push((bare, shows, frame.dev.capture, !skip, paced, asked));
        // As the renderer reads back a frame riding with captures: a bare one is 1 pixel wide, one
        // showing a part of shading 3, another 2.
        frame.dev.captured = frame.dev.capture.then(|| {
            let width = if bare {
                1
            } else if shows {
                3
            } else {
                2
            };
            let pixels = vec![0; width * 4];
            Ok(Shot {
                size: [width as u32, 1],
                pixels,
            })
        });
    }
    let expected = [
        (true, false, true, false, false, false),
        // Bare too, as the riding capture decides, before its frame is known rendered.
        (true, false, false, false, false, false),
        (false, false, true, true, true, true),
        (false, false, false, true, true, true),
        (false, true, true, false, false, true),
        (false, true, false, false, false, true),
        (false, false, false, true, true, true),
    ];
    assert_eq!(frames, expected);
    let mut widths = [0; 3];
    for _ in 0..3 {
        let (line, _) = answers.recv_timeout(DEADLINE).expect("an answer");
        let answer: Value = serde_json::from_str(&line).expect("an answer's JSON");
        let id = answer["id"].as_u64().expect("its ID") as usize;
        widths[id - 1] = answer["result"]["width"]
            .as_u64()
            .expect("a capture's width");
    }
    assert_eq!(
        widths,
        [1, 2, 3],
        "the game's own view bare, the next as it's shown, the last showing its roughness"
    );
    drop(reader);
}

/// A capture rides on with frames that show a texture still decoding, or meshes or textures
/// streaming, until one shows everything.
///
/// That capture says nothing was on its way. A capture that has waited past its bound takes the
/// next frame that brings the view back, saying something was. Its bound is longer while a pipeline
/// is being made, because what stands in looks finished.
#[test]
fn a_capture_waits_within_its_bound_for_assets_to_stream() {
    let (mut api, _) = started("Api Streaming Captures");
    let mut cx = Context::seeded(12);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let dir = Scratch::new("api-streaming-capture");
    fs::create_dir_all(&dir.0).expect("a directory");
    let (to, answers) = mpsc::channel();
    let past = |bound: Duration| {
        let long_ago = Instant::now().checked_sub(bound + Duration::from_secs(1));
        long_ago.expect("a time that long ago")
    };
    let asked = [past(COMPILE_WAIT), past(CAPTURE_WAIT), Instant::now()];
    for (id, since) in (1..).zip(asked) {
        api.asked.push(Capturing {
            connection: 1,
            probe: None,
            reply: reply(id, &to),
            path: Some(dir.0.join(format!("{id}.png"))),
            at: None,
            own: false,
            view_mode: None,
            rect: None,
            most_side: None,
            light: false,
            paths: None,
            most_taken: 0,
            since,
        });
    }
    // The next answer: its capture's ID, and whether it says what it shows was still on its way.
    let answer = |timeout| {
        let (line, _) = answers.recv_timeout(timeout).ok()?;
        let answer: Value = serde_json::from_str(&line).expect("an answer's JSON");
        let id = answer["id"].as_u64().expect("its ID");
        Some((id, answer["result"]["streaming"].as_bool()))
    };
    // As the renderer reads back each frame riding with captures: three with a pipeline being made,
    // a texture decoding or meshes streaming, then one with nothing on its way.
    api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    api.frame_back(&mut frame, &cx, &stepper);
    for (pipelines, loading, streaming, answered) in [
        (1, 0, 0, Some((1, Some(true)))),
        (0, 1, 0, Some((2, Some(true)))),
        (0, 0, 2, None),
        (0, 0, 0, Some((3, Some(false)))),
    ] {
        assert!(frame.dev.capture, "a capture rides with the frame");
        frame.loading = loading;
        frame.streaming = Streaming {
            assets: streaming,
            bytes: 64 * streaming as u64,
            pipelines,
        };
        frame.dev.captured = Some(Ok(Shot {
            size: [1, 1],
            pixels: vec![0; 4],
        }));
        api.serve(&mut cx, &mut Stack::default(), &mut stepper);
        api.frame_back(&mut frame, &cx, &stepper);
        if answered.is_some() {
            assert_eq!(answer(DEADLINE), answered);
        }
        assert_eq!(answer(Duration::from_millis(30)), None, "the rest wait");
    }
    assert!(!frame.dev.capture, "nothing rides once all are answered");
}

/// A non-path-traced capture waits for bounce light to settle within [`CAPTURE_WAIT`], while
/// `Context::loading().is_empty()` stays unaffected and path-traced captures never stall on
/// bounce light.
#[test]
fn bounce_light_settling_holds_regular_captures_but_not_loading_or_path_traced() {
    let (mut api, _) = started("Api Bounce Settling");
    let mut cx = Context::seeded(19);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let dir = Scratch::new("api-bounce-settling");
    fs::create_dir_all(&dir.0).expect("a directory");
    let (to, answers) = mpsc::channel();
    let past = CAPTURE_WAIT + Duration::from_secs(1);
    let long_ago = Instant::now()
        .checked_sub(past)
        .expect("a time that long ago");
    for (id, since) in [(1, long_ago), (2, Instant::now())] {
        api.asked.push(Capturing {
            connection: 1,
            probe: None,
            reply: reply(id, &to),
            path: Some(dir.0.join(format!("{id}.png"))),
            at: None,
            own: false,
            view_mode: None,
            rect: None,
            most_side: None,
            light: false,
            paths: None,
            most_taken: 0,
            since,
        });
    }
    let answer = |timeout| {
        let (line, _) = answers.recv_timeout(timeout).ok()?;
        let answer: Value = serde_json::from_str(&line).expect("an answer's JSON");
        let id = answer["id"].as_u64().expect("its ID");
        Some((id, answer["result"]["streaming"].as_bool()))
    };
    // Bounce light settling does not stall `Context::loading()`.
    assert!(cx.loading().is_empty());
    api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    api.frame_back(&mut frame, &cx, &stepper);
    assert!(frame.dev.capture);
    frame.bounce_light_settling = true;
    frame.dev.captured = Some(Ok(Shot {
        size: [1, 1],
        pixels: vec![0; 4],
    }));
    api.frame_back(&mut frame, &cx, &stepper);
    // Past CAPTURE_WAIT takes the frame even while settling, reporting streaming=true; the fresh
    // capture keeps riding.
    assert_eq!(answer(DEADLINE), Some((1, Some(true))), "timed out");
    assert_eq!(answer(Duration::from_millis(30)), None, "still settling");
    assert!(frame.dev.capture, "fresh capture still rides");
    // Once bounce light finishes settling, the waiting capture answers cleanly.
    frame.bounce_light_settling = false;
    frame.dev.captured = Some(Ok(Shot {
        size: [1, 1],
        pixels: vec![0; 4],
    }));
    api.frame_back(&mut frame, &cx, &stepper);
    assert_eq!(answer(DEADLINE), Some((2, Some(false))), "settled");
    assert!(!frame.dev.capture);

    // Path-traced captures ignore bounce_light_settling completely once all path samples arrive.
    api.asked.push(Capturing {
        connection: 1,
        probe: None,
        reply: reply(3, &to),
        path: Some(dir.0.join("3.png")),
        at: None,
        own: false,
        view_mode: Some(PATHS),
        rect: None,
        most_side: None,
        light: false,
        paths: None,
        most_taken: 0,
        since: Instant::now(),
    });
    api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    api.frame_back(&mut frame, &cx, &stepper);
    assert!(frame.dev.capture);
    frame.dev.view_mode = Some(PATHS);
    frame.dev.path_traced = Some(gg_api::PATH_SAMPLES);
    frame.bounce_light_settling = true;
    frame.dev.captured = Some(Ok(Shot {
        size: [1, 1],
        pixels: vec![0; 4],
    }));
    api.frame_back(&mut frame, &cx, &stepper);
    assert_eq!(
        answer(DEADLINE),
        Some((3, Some(false))),
        "path traced ignores bounce light settling"
    );
    assert!(!frame.dev.capture);
}

/// Paths traced as a view shows them unless a capture says how far they bounce.
const PATHS: ViewMode = ViewMode::PathTraced {
    samples: None,
    bounces: gg_renderer::TRACED_BOUNCES,
};

/// A capture waits for lamps' shadows once nothing loads, however long the load took, and no more
/// than [`LAMPS_WAIT`] frames of lamps that never settle.
#[test]
fn a_capture_waits_for_lamps_shadows_from_the_loads_end() {
    let (mut api, _) = started("Api Lamps Settling");
    let mut cx = Context::seeded(23);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let dir = Scratch::new("api-lamps-settling");
    fs::create_dir_all(&dir.0).expect("a directory");
    let (to, answers) = mpsc::channel();
    let mut ask = |api: &mut Api, frame: &mut Extracted, id| {
        api.asked.push(Capturing {
            connection: 1,
            probe: None,
            reply: reply(id, &to),
            path: Some(dir.0.join(format!("{id}.png"))),
            at: None,
            own: false,
            view_mode: None,
            rect: None,
            most_side: None,
            light: false,
            paths: None,
            most_taken: 0,
            // Asked later than now, so a slow machine doesn't end the wait by `CAPTURE_WAIT`.
            since: Instant::now() + Duration::from_secs(3600),
        });
        api.serve(&mut cx, &mut Stack::default(), &mut stepper);
        api.frame_back(frame, &cx, &stepper);
        assert!(frame.dev.capture);
    };
    let back = |api: &mut Api, frame: &mut Extracted| {
        frame.dev.captured = Some(Ok(Shot {
            size: [1, 1],
            pixels: vec![0; 4],
        }));
        api.frame_back(frame, &Context::seeded(23), &Stepper::default());
        frame.dev.capture
    };
    frame.lamps_settling = true;
    ask(&mut api, &mut frame, 1);
    frame.loading = 1;
    assert!(
        (0..2 * LAMPS_WAIT).all(|_| back(&mut api, &mut frame)),
        "it loads"
    );
    frame.loading = 0;
    assert!((0..12).all(|_| back(&mut api, &mut frame)), "they settle");
    frame.lamps_settling = false;
    assert!(!back(&mut api, &mut frame), "they settled");
    assert!(answers.recv_timeout(DEADLINE).is_ok());
    frame.lamps_settling = true;
    ask(&mut api, &mut frame, 2);
    let waited = (0..2 * LAMPS_WAIT).position(|_| !back(&mut api, &mut frame));
    assert!(
        waited.is_some_and(|frames| frames <= LAMPS_WAIT as usize),
        "{waited:?}"
    );
    assert!(answers.recv_timeout(DEADLINE).is_ok());
}

/// A capture of paths traced rides on while the frames' pixels have taken fewer than
/// [`gg_api::PATH_SAMPLES`].
///
/// It takes the first frame whose pixels have taken them all. A capture that has waited past its
/// bound fails, saying how many samples the pixels took.
#[test]
fn a_capture_of_paths_traced_waits_for_their_samples() {
    let (mut api, _) = started("Api Traced Captures");
    let mut cx = Context::seeded(13);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let dir = Scratch::new("api-traced-capture");
    fs::create_dir_all(&dir.0).expect("a directory");
    let (to, answers) = mpsc::channel();
    let past = TRACE_WAIT + Duration::from_secs(1);
    let long_ago = Instant::now()
        .checked_sub(past)
        .expect("a time that long ago");
    for (id, since) in [(1, long_ago), (2, Instant::now())] {
        api.asked.push(Capturing {
            connection: 1,
            probe: None,
            reply: reply(id, &to),
            path: Some(dir.0.join(format!("{id}.png"))),
            at: None,
            own: false,
            view_mode: Some(PATHS),
            rect: None,
            most_side: None,
            light: false,
            paths: None,
            most_taken: 0,
            since,
        });
    }
    // The next answer: its capture's ID, and its error's code if it failed.
    let answer = |timeout| {
        let (line, _) = answers.recv_timeout(timeout).ok()?;
        let answer: Value = serde_json::from_str(&line).expect("an answer's JSON");
        let id = answer["id"].as_u64().expect("its ID");
        let code = answer["error"]["code"].as_str().map(str::to_owned);
        Some((
            id,
            code,
            answer["error"]["message"].as_str().map(str::to_owned),
        ))
    };
    // As the renderer reads back each frame riding with captures: paths short of their samples,
    // then all of them.
    for taken in [4, 512, gg_api::PATH_SAMPLES] {
        api.serve(&mut cx, &mut Stack::default(), &mut stepper);
        api.frame_back(&mut frame, &cx, &stepper);
        assert!(frame.dev.capture, "a capture rides with the frame");
        frame.dev.path_traced = Some(taken);
        frame.dev.captured = Some(Ok(Shot {
            size: [1, 1],
            pixels: vec![0; 4],
        }));
    }
    let (id, code, message) = answer(DEADLINE).expect("an answer past its bound");
    assert_eq!((id, code.as_deref()), (1, Some("api.path_traced")));
    let message = message.expect("a message");
    assert!(message.contains("took 4 of 1024"), "{message}");
    assert_eq!(answer(Duration::from_millis(30)), None, "waiting still");
    api.frame_back(&mut frame, &cx, &stepper);
    let (id, code, _) = answer(DEADLINE).expect("an answer once all are taken");
    assert_eq!((id, code), (2, None));
    assert!(!frame.dev.capture, "nothing rides once both are answered");

    // Interactive path tracing accumulates without a sample cap, and a capture asked once the
    // viewport has already accumulated past `PATH_SAMPLES` completes immediately.
    assert_eq!(
        PATHS.renderer(),
        gg_renderer::ViewMode::PathTraced {
            samples: None,
            bounces: gg_renderer::TRACED_BOUNCES,
        }
    );
    api.asked.push(Capturing {
        connection: 1,
        probe: None,
        reply: reply(3, &to),
        path: Some(dir.0.join("3.png")),
        at: None,
        own: false,
        view_mode: Some(PATHS),
        rect: None,
        most_side: None,
        light: false,
        paths: None,
        most_taken: 0,
        since: Instant::now(),
    });
    api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    api.frame_back(&mut frame, &cx, &stepper);
    assert!(frame.dev.capture);
    frame.dev.path_traced = Some(gg_api::PATH_SAMPLES + 512);
    frame.dev.captured = Some(Ok(Shot {
        size: [1, 1],
        pixels: vec![0; 4],
    }));
    api.frame_back(&mut frame, &cx, &stepper);
    let (id, code, _) = answer(DEADLINE).expect("an answer past PATH_SAMPLES");
    assert_eq!((id, code), (3, None));
    assert!(!frame.dev.capture);
}

/// A capture that says how many paths to wait for waits as long as pixels keep taking them, however
/// long ago it was asked, and answers how many they took. They take no more than it asks, whatever
/// waits behind it. It fails once they take none for [`TRACE_WAIT`].
#[test]
fn a_capture_waits_for_the_paths_it_asks_while_they_come() {
    let (mut api, _) = started("Api Paths Asked");
    let mut cx = Context::seeded(15);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let dir = Scratch::new("api-paths-asked");
    fs::create_dir_all(&dir.0).expect("a directory");
    let (to, answers) = mpsc::channel();
    let long_ago = Instant::now()
        .checked_sub(TRACE_WAIT + Duration::from_secs(1))
        .expect("a time that long ago");
    let path = dir.0.join("light.pfm");
    let asked = |id, path: &Path| Capturing {
        connection: 1,
        probe: None,
        reply: reply(id, &to),
        path: Some(path.to_owned()),
        at: None,
        own: false,
        view_mode: Some(PATHS),
        light: true,
        rect: None,
        most_side: None,
        paths: Some(4_096),
        since: long_ago,
        most_taken: 0,
    };
    api.asked.push(asked(1, &path));
    api.asked.push(Capturing {
        view_mode: Some(ViewMode::PathTraced {
            samples: None,
            bounces: 0,
        }),
        paths: Some(8),
        ..asked(3, &path)
    });
    let most = |cx: &Context| match cx.dev.viewport.for_frame() {
        Some(ViewMode::PathTraced { samples, .. }) => samples,
        _ => None,
    };
    let light = gg_api::pfm::Image {
        size: [1, 1],
        pixels: vec![[0.25, 70_000.0, 0.0]],
    };
    // Paths past the default count, short of those asked, then enough.
    for taken in [4, 2_048, 4_100] {
        api.serve(&mut cx, &mut Stack::default(), &mut stepper);
        assert_eq!(most(&cx), Some(4_096));
        api.frame_back(&mut frame, &cx, &stepper);
        assert!(frame.dev.capture && frame.dev.light, "it reads the light");
        frame.dev.path_traced = Some(taken);
        frame.dev.lit = Some(Ok(light.clone()));
    }
    api.frame_back(&mut frame, &cx, &stepper);
    let (line, _) = answers.recv_timeout(DEADLINE).expect("an answer");
    let answer: Value = serde_json::from_str(&line).expect("an answer's JSON");
    assert_eq!(answer["result"]["paths"], 4_100, "{line}");
    let written = fs::read(&path).expect("the light, written");
    assert_eq!(gg_api::pfm::decode(&written), Ok(light.clone()));
    assert!(!frame.dev.capture);
    api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    assert_eq!(most(&cx), Some(8));
    api.asked.clear();
    api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    assert_eq!(cx.dev.viewport.paths, None);

    // Paths that start over each frame, as in a world that moves, never come to more.
    api.asked.push(asked(2, &path));
    for taken in [4, 4] {
        api.serve(&mut cx, &mut Stack::default(), &mut stepper);
        api.frame_back(&mut frame, &cx, &stepper);
        for riding in &mut api.riding {
            riding.since = long_ago;
        }
        frame.dev.path_traced = Some(taken);
        frame.dev.lit = Some(Ok(light.clone()));
    }
    api.frame_back(&mut frame, &cx, &stepper);
    let (line, _) = answers.recv_timeout(DEADLINE).expect("a failure");
    let answer: Value = serde_json::from_str(&line).expect("an answer's JSON");
    assert_eq!(answer["error"]["code"], "api.path_traced", "{line}");
    let message = answer["error"]["message"].as_str().expect("a message");
    assert!(message.contains("took 4 of 4096"), "{message}");
}

/// A capture that says how many paths to wait for fails as the connection that asked closes, so
/// paths nobody waits for hold up no capture of another kind.
///
/// `gg` asks with a key, and whoever asks with that key again learns so.
#[test]
fn a_capture_of_the_paths_it_asks_ends_with_its_connection() {
    let (mut api, session) = started("Api Left Captures");
    let mut cx = Context::seeded(16);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let dir = Scratch::new("api-left-capture");
    fs::create_dir_all(&dir.0).expect("a directory");
    let [left, next] = ["left.png", "next.png"].map(|name| dir.0.join(name));
    let connecting = session.clone();
    let wanted = [left.clone(), next.clone()];
    let client = move |mut client: Client| {
        let [left, next] = wanted;
        let paths = json!({"view_mode": "path_traced", "paths": 1_000_000, "path": left});
        let soon = Some(Duration::from_millis(100));
        client.set_timeout(soon).expect("a timeout");
        let given_up = client.call_keyed("capture", paths.clone(), Some("left"));
        let given_up = given_up.expect_err("too many paths to wait for");
        assert_eq!(given_up.code, gg_api::codes::API_TIMEOUT.as_str());
        drop(client);
        let mut client = Client::connect(&connecting, "test", DEADLINE).expect("it connects");
        let next = client.call("capture", json!({ "path": next }));
        next.expect("a capture past the one left");
        client.call_again("capture", paths, "left").map(drop)
    };
    // Pixels take a path a frame, far from those asked for.
    let mut taken = 0;
    let back = |api: &mut Api, cx: &mut Context, stepper: &Stepper| {
        api.frame_back(&mut frame, cx, stepper);
        let traces = ViewMode::traces(api.view_mode.as_ref());
        taken += 1;
        frame.dev.path_traced = traces.then_some(taken);
        frame.dev.captured = frame.dev.capture.then(|| {
            Ok(Shot {
                size: [1, 1],
                pixels: vec![0; 4],
            })
        });
    };
    let again = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        back,
    );
    let failure = again.expect_err("the capture ended with its connection");
    assert_eq!(failure.code, "api.path_traced", "{failure:?}");
    assert!(next.is_file());
    assert!(!left.exists(), "nothing is written for a client gone");
    assert!(api.asked.is_empty() && api.riding.is_empty());
}

/// An `images` has frames list their images until one frame brings its images back.
///
/// It rides on past a frame that didn't render. The frame that brings its images back answers it,
/// as the API names them. Then no frame lists.
#[test]
fn images_ride_with_frames_until_one_brings_them_back() {
    let (mut api, _) = started("Api Images");
    let mut cx = Context::seeded(14);
    let mut stepper = Stepper::default();
    stepper.pause();
    let mut frame = Extracted::default();
    let (to, answers) = mpsc::channel();
    api.images_asked.push(reply(1, &to));
    api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    assert!(!api.is_idle(&stepper), "waiting for a frame");
    api.frame_back(&mut frame, &cx, &stepper);
    assert!(frame.dev.list_images, "the frame lists");
    // That frame didn't render, and brings none back.
    api.frame_back(&mut frame, &cx, &stepper);
    assert!(frame.dev.list_images, "the next lists too");
    assert!(answers.try_recv().is_err(), "unanswered");
    frame.dev.images = Some(vec![gg_renderer::FrameImage {
        name: "bloom 1",
        kind: gg_renderer::ImageKind::Hdr,
        size: [32, 16],
    }]);
    api.frame_back(&mut frame, &cx, &stepper);
    let (line, _) = answers.recv_timeout(DEADLINE).expect("an answer");
    let answer: Value = serde_json::from_str(&line).expect("an answer's JSON");
    assert_eq!(answer["id"], 1);
    let listed = json!({"images": [{"name": "bloom 1", "kind": "hdr", "size": [32, 16]}]});
    assert_eq!(answer["result"], listed);
    assert!(!frame.dev.list_images, "nothing rides once it's answered");
    assert!(api.is_idle(&stepper), "nothing waits");
}

/// A capture with `at` and no path answers the shot's bytes at that pixel (`None` outside the
/// view).
///
/// It writes no PNG and numbers no engine one. With a path, it writes the PNG too.
#[test]
fn a_capture_with_a_pixel_answers_its_bytes_and_writes_nothing() {
    let (mut api, _) = started("Api Pixel Captures");
    let mut cx = Context::seeded(13);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let dir = Scratch::new("api-probe");
    fs::create_dir_all(&dir.0).expect("a directory");
    let (to, answers) = mpsc::channel();
    let written = dir.0.join("both.png");
    let (part, small) = (dir.0.join("part.png"), dir.0.join("small.png"));
    // Each path, pixel, rect and most side.
    let asks = [
        (None, [1.5, 0.0], None, None),
        (None, [2.0, 0.0], None, None),
        (None, [0.0, 1.0], None, None),
        (Some(written.clone()), [1.0, 1.0], None, None),
        // `at` stays a pixel of the whole view.
        (Some(part.clone()), [1.0, 1.0], Some([1, 0, 5, 2]), None),
        (Some(small.clone()), [0.0, 0.0], None, Some(1)),
        (
            Some(dir.0.join("none.png")),
            [0.0, 0.0],
            Some([2, 0, 1, 1]),
            None,
        ),
    ];
    for (id, (path, at, rect, most_side)) in asks.into_iter().enumerate() {
        api.asked.push(Capturing {
            connection: 1,
            probe: None,
            reply: reply(id as u64, &to),
            path,
            at: Some(at),
            own: false,
            view_mode: None,
            rect,
            most_side,
            light: false,
            paths: None,
            most_taken: 0,
            since: Instant::now(),
        });
    }
    api.serve(&mut cx, &mut Stack::default(), &mut stepper);
    api.frame_back(&mut frame, &cx, &stepper);
    assert!(frame.dev.capture, "the captures ride with the frame");
    assert_eq!(
        frame.dev.capture_pixel, None,
        "shared captures need the full image"
    );
    // A 2 by 2 view: top row, then bottom.
    frame.dev.captured = Some(Ok(Shot {
        size: [2, 2],
        pixels: vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16],
    }));
    api.frame_back(&mut frame, &cx, &stepper);
    let mut answered = [const { None }; 7];
    for _ in 0..7 {
        let (line, _) = answers.recv_timeout(DEADLINE).expect("an answer");
        let answer: Value = serde_json::from_str(&line).expect("an answer's JSON");
        let id = answer["id"].as_u64().expect("its ID") as usize;
        let result = answer.get("result").unwrap_or(&answer["error"]);
        answered[id] = Some(result.clone());
    }
    let [a, b, c, d, e, f, g] = answered.map(|answer| answer.expect("answered"));
    let size = |answer: &Value| [answer["width"].clone(), answer["height"].clone()];
    assert_eq!(
        (size(&e), &e["pixel"]),
        ([json!(1), json!(2)], &json!([13, 14, 15, 16]))
    );
    assert!(part.is_file() && small.is_file());
    assert_eq!(size(&f), [json!(1), json!(1)], "scaled to its most side");
    assert_eq!(g["code"], "api.no_view", "a rect with none of the view");
    assert_eq!(a["pixel"], json!([5, 6, 7, 8]), "the pixel 1.5 falls in");
    assert_eq!(b["pixel"], Value::Null, "outside the view");
    assert_eq!(c["pixel"], json!([9, 10, 11, 12]), "the bottom row");
    for probe in [&a, &b, &c] {
        assert_eq!(probe["path"], Value::Null, "no PNG without a path");
    }
    assert_eq!(api.numbered, 0, "none named for the engine's directory");
    assert_eq!(d["pixel"], json!([13, 14, 15, 16]));
    assert_eq!(d["path"], json!(written));
    assert!(written.is_file(), "a path asked for is written");
}

/// The viewport sees a different entity through a different projection. A capture's pick may
/// arrive after the viewport takes over again.
#[test]
fn a_pixel_uses_the_entity_and_projection_of_its_captured_view() {
    let (mut api, session) = started("Api Pixel Views");
    let mut cx = Context::seeded(11);
    let world = cx.world_mut();
    let [hero, other] = ["Hero", "Other"].map(|name| {
        let entity = world.spawn((Transform::IDENTITY, Name(name.to_owned())));
        world.id(entity).expect("alive")
    });
    let view = Viewport {
        origin: [10, 20],
        size: [2, 1],
    };
    let mut frame = Extracted::default();
    let mut stepper = Stepper::default();
    stepper.pause();
    api.set_viewport(
        &mut cx,
        gg_api::ViewportSettings {
            viewpoint: Some(Some(at_z(3.0))),
            ..gg_api::ViewportSettings::default()
        },
        "editor",
    );
    let client = |mut client: Client| {
        [true, false].map(|own| {
            gg_api::pixel::read(
                |method, params| client.call(method, params),
                [1.5, 0.0],
                own,
            )
            .expect("a reading")
        })
    };
    let mut answers = Vec::new();
    let mut delayed = Vec::new();
    let back = |api: &mut Api, cx: &mut Context, stepper: &Stepper| {
        cx.take_answers(&answers);
        api.frame_back(&mut frame, cx, stepper);
        cx.extract(&mut frame, view);
        answers.clear();
        answers.append(&mut delayed);
        if let Some(pick) = frame.dev.probe {
            assert_eq!(pick.pixel, [1, 0]);
            let id = if frame.dev.bare { hero } else { other };
            delayed.push((pick.tag, id.get()));
        }
        if frame.dev.capture {
            assert_eq!(frame.dev.capture_pixel, Some([1, 0]));
            frame.dev.captured = Some(Ok(Shot {
                size: [1, 1],
                pixels: vec![255; 4],
            }));
        }
    };
    let [own, shown] = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        back,
    );
    assert_eq!(own.entity.name.as_deref(), Some("Hero"));
    assert_eq!(own.size, view.size);
    assert_eq!(own.shown, Some([255; 3]));
    assert_eq!(shown.entity.name.as_deref(), Some("Other"));
    assert_eq!(own.distance, None);
    assert_eq!(shown.distance, Some(f64::from(0.1_f32)));
    let source = shown.source.expect("view and frames");
    assert_eq!(source.view.viewpoint, at_z(3.0));
    assert!(source.frames.windows(2).all(|pair| pair[0] < pair[1]));
}

/// A pick answers the entity drawn at its pixel, named, and its parent.
///
/// It answers none where nothing is, or outside the view. An entity gone by the answer is given
/// only by ID. So is any entity for a client with `view` but not `read` of `Name`.
#[test]
fn a_pick_is_answered_with_the_entity_drawn_there() {
    let (mut api, session) = started("Api Picks");
    let mut cx = Context::seeded(11);
    let world = cx.world_mut();
    let hero = world.spawn((Transform::IDENTITY, Name("Hero".to_owned())));
    let ghost = world.spawn((Transform::IDENTITY, Name("Ghost".to_owned())));
    let squad = world.spawn((Transform::IDENTITY, Name("Squad".to_owned())));
    world.set_parent(hero, Some(squad)).expect("alive");
    let [hero, ghost, squad] = [hero, ghost, squad].map(|entity| world.id(entity).expect("alive"));
    world
        .despawn(world.entity(ghost).expect("alive"))
        .expect("despawned");
    let view = Viewport {
        origin: [10, 20],
        size: [100, 50],
    };
    let mut frame = Extracted::default();
    cx.extract(&mut frame, view);
    let mut stepper = Stepper::default();
    let granted = session.clone();
    let client = move |mut client: Client| {
        let pick = |client: &mut Client, at: [f64; 2]| {
            (client.call_as::<Picked>("pick", json!({ "at": at }))).expect("an answer")
        };
        let ats = [[3.5, 4.0], [60.0, 4.0], [80.0, 4.0], [-1.0, 4.0]];
        let picked = ats.map(|at| pick(&mut client, at));
        let names = [&["view"][..], &["view", "read:Name"]].map(|grant| {
            let grant = Some(grant.iter().map(|&name| name.to_owned()).collect());
            let connected = Client::connect_granted(&granted, "test", grant, DEADLINE);
            let mut client = connected.expect("it connects");
            let picked = pick(&mut client, [3.5, 4.0]);
            (picked.name, picked.parent_name)
        });
        (picked, names)
    };
    // As the renderer answers: the hero draws at columns up to 50, the ghost's pixels from 70,
    // nothing between.
    let mut answers = Vec::new();
    let back = |api: &mut Api, cx: &mut Context, stepper: &Stepper| {
        cx.take_answers(&answers);
        api.frame_back(&mut frame, cx, stepper);
        cx.extract(&mut frame, view);
        answers.clear();
        answers.extend(frame.picks.iter().map(|pick| {
            let id = match pick.pixel[0] {
                0..50 => hero.get(),
                70.. => ghost.get(),
                _ => 0,
            };
            (pick.tag, id)
        }));
    };
    let (picked, names) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        back,
    );
    let picked = picked.map(|picked| (picked.id, picked.name, picked.parent, picked.parent_name));
    let squad = (Some(squad.to_string()), Some("Squad".to_owned()));
    let expected = [
        (
            Some(hero.to_string()),
            Some("Hero".to_owned()),
            squad.0,
            squad.1,
        ),
        (None, None, None, None),
        (Some(ghost.to_string()), None, None, None),
        (None, None, None, None),
    ];
    assert_eq!(picked, expected);
    let named = (Some("Hero".to_owned()), Some("Squad".to_owned()));
    assert_eq!(names, [(None, None), named], "`view`, then `read:Name` too");
    assert!(api.picks.is_empty());
}

/// A cast from the view's middle hits the nearest 3D collider, past the one the camera is inside,
/// or the next past one excluded.
///
/// The hit is named for a client that reads names. Through a pixel beside the colliders, or outside
/// the view, the cast hits nothing. A projection gives an entity's pixel, the camera's turn to it
/// and its distance. A point behind the camera has no pixel. Both fail before a frame has drawn
/// the view.
#[test]
fn a_cast_hits_the_collider_through_a_pixel_and_a_projection_finds_a_point() {
    use std::f32::consts::FRAC_PI_2;

    use gg_api::{Hit, ScreenPoint};
    use gg_core::math::Quat;
    use gg_renderer::Projection;

    use crate::{BodyType, RigidBody3D, SphereCollider3D};

    let undrawn = Context::seeded(1);
    let failed = view::cast(&undrawn, CastAlong::View(None), None, true)
        .map(|_| ())
        .unwrap_err();
    assert_eq!(failed.code, "api.no_view");
    let point = super::parse::WorldToScreenTarget::Point([0.0; 3]);
    let failed = view::world_to_screen(&undrawn, point)
        .map(|_| ())
        .unwrap_err();
    assert_eq!(failed.code, "api.no_view");

    let (mut api, session) = started("Api Casts");
    let mut cx = Context::seeded(12);
    let world = cx.world_mut();
    let at = |x, z| Transform {
        translation: DVec3::new(x, 0.0, z),
        ..Transform::IDENTITY
    };
    let fixed = RigidBody3D {
        body_type: BodyType::Static,
        ..RigidBody3D::default()
    };
    let ball = SphereCollider3D::default();
    let named = |name: &str| Name(name.to_owned());
    // The camera stands inside it, as in a first-person player's.
    world.spawn((at(0.0, 0.0), fixed, ball, named("Eye")));
    let near = world.spawn((at(0.0, -5.0), fixed, ball, named("Near")));
    let far = world.spawn((at(0.0, -10.0), fixed, ball, named("Far")));
    world.spawn((at(3.0, -10.0), named("Beside")));
    let [near, far] = [near, far].map(|entity| world.id(entity).expect("alive").to_string());
    crate::physics::step_physics(world);
    // A right angle from bottom to top, twice as wide: at 10 deep, 10 up and 20 across.
    cx.set_viewpoint(Viewpoint {
        position: DVec3::ZERO,
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: FRAC_PI_2,
            near: 0.1,
        },
    });
    let view = Viewport {
        origin: [10, 20],
        size: [100, 50],
    };
    cx.extract(&mut Extracted::default(), view);
    // A line, which would never hit here, says so.
    let line = CastAlong::Line([-3.0, 0.0], [3.0, 0.0]);
    let refused = view::cast(&cx, line, None, true).map(|_| ()).unwrap_err();
    assert_eq!(refused.code, "api.bad_params");
    let granted = session.clone();
    let client = move |mut client: Client| {
        let mut cast = |params| client.call_as::<Hit>("cast", params).expect("an answer");
        let hits = [
            cast(json!({})),
            cast(json!({"exclude": "Near"})),
            cast(json!({"at": [90, 25]})),
            cast(json!({"at": [-1, 25]})),
        ];
        let grant = Some(vec!["view".to_owned()]);
        let connected = Client::connect_granted(&granted, "test", grant, DEADLINE);
        let mut viewer = connected.expect("it connects");
        let unnamed = viewer.call_as::<Hit>("cast", json!({})).expect("an answer");
        let ungranted =
            viewer.call_as::<ScreenPoint>("world_to_screen", json!({"entity": "Beside"}));
        let mut project =
            |params| (client.call_as::<ScreenPoint>("world_to_screen", params)).expect("an answer");
        let beside = project(json!({"entity": "Beside"}));
        let behind = project(json!({"point": [0, 0, 5]}));
        (hits, unnamed, ungranted.map(|_| ()), beside, behind)
    };
    let (hits, unnamed, ungranted, beside, behind) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        client,
        |_, _, _| {},
    );
    let [first, past, aside, outside] = hits;
    let hit = |id: &str, name: &str, z: f64, distance: f32| Hit {
        id: Some(id.to_owned()),
        name: Some(name.to_owned()),
        point: Some([0.0, 0.0, z]),
        normal: Some([0.0, 0.0, 1.0]),
        distance: Some(distance),
    };
    let close = |a: &Hit, b: &Hit| {
        let points = a
            .point
            .zip(b.point)
            .is_some_and(|(a, b)| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4));
        let distances = a
            .distance
            .zip(b.distance)
            .is_some_and(|(a, b)| (a - b).abs() < 1e-4);
        a.id == b.id && a.name == b.name && points && distances
    };
    assert!(close(&first, &hit(&near, "Near", -4.5, 4.5)), "{first:?}");
    assert!(close(&past, &hit(&far, "Far", -9.5, 9.5)), "{past:?}");
    let nothing = Hit {
        id: None,
        name: None,
        point: None,
        normal: None,
        distance: None,
    };
    assert_eq!((aside, outside), (nothing.clone(), nothing));
    assert_eq!(
        (unnamed.id, unnamed.name),
        (Some(near), None),
        "`view` alone"
    );
    assert_eq!(
        ungranted.map_err(|error| error.code),
        Err("api.ungranted".to_owned())
    );
    // Three across at 10 deep is 3/20 of half the view right of its middle.
    assert_eq!(beside.point, [3.0, 0.0, -10.0]);
    let [x, y] = beside.at.expect("in the view");
    assert!(
        (x - 57.5).abs() < 1e-9 && (y - 25.0).abs() < 1e-9,
        "{beside:?}"
    );
    let [right, up] = beside.turn.expect("a perspective");
    assert!(
        (right - gg_core::math::libm::atan(0.3)).abs() < 1e-9 && up.abs() < 1e-9,
        "{beside:?}"
    );
    assert!(
        (beside.distance - 109.0_f64.sqrt()).abs() < 1e-9,
        "{beside:?}"
    );
    assert_eq!((behind.at, behind.distance), (None, 5.0));
    let [right, _] = behind.turn.expect("a perspective");
    assert!(
        (right.abs() - std::f64::consts::PI).abs() < 1e-9,
        "{behind:?}"
    );
}

/// A cast meets a 2D collider where the collider holds the point the ray crosses z = 0, facing the
/// camera.
///
/// `entity` answers what an entity touched at the last step, each way. It also answers the box
/// along the world's axes round what the entity draws.
#[test]
fn a_cast_hits_2d_colliders_and_an_entity_says_what_it_touches_and_its_box() {
    use gg_core::math::{Quat, Vec2};
    use gg_renderer::{Projection, Sprite};

    use crate::{BodyType, BoxCollider2D, RigidBody2D};

    let mut cx = Context::seeded(13);
    let world = cx.world_mut();
    let at = |x, y| Transform {
        translation: DVec3::new(x, y, 0.0),
        ..Transform::IDENTITY
    };
    let body = |body_type| RigidBody2D {
        body_type,
        ..RigidBody2D::default()
    };
    let size = |width, height| BoxCollider2D {
        size: Vec2::new(width, height),
        ..BoxCollider2D::default()
    };
    let named = |name: &str| Name(name.to_owned());
    let ground = (at(0.0, 0.0), body(BodyType::Static), size(8.0, 1.0));
    let ground = world.spawn((ground.0, ground.1, ground.2, named("Ground")));
    // Sunk into the ground a little, to touch it at the first step.
    let crate_ = (at(0.0, 0.95), body(BodyType::Dynamic), size(1.0, 1.0));
    let crate_ = world.spawn((crate_.0, crate_.1, crate_.2, named("Crate")));
    let wall = Transform {
        scale: Vec3::new(4.0, 1.0, 1.0),
        ..at(20.0, 0.0)
    };
    let wall = world.spawn((wall, Sprite::default()));
    crate::physics::step_physics(world);
    let [ground, crate_, wall] =
        [ground, crate_, wall].map(|entity| world.id(entity).expect("alive"));
    // From 10 up, 5 pixels a unit: the view's middle is over the origin.
    cx.set_viewpoint(Viewpoint {
        position: DVec3::new(0.0, 0.0, 10.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Orthographic {
            height: 10.0,
            near: 0.1,
            far: 100.0,
        },
    });
    let view = Viewport {
        origin: [0, 0],
        size: [100, 50],
    };
    cx.extract(&mut Extracted::default(), view);
    let along = |along, exclude: Option<&str>| {
        let exclude = exclude.map(Subject::of);
        view::cast(&cx, along, exclude, true).expect("a cast")
    };
    let cast = |at, exclude| along(CastAlong::View(at), exclude);
    let middle = cast(None, None);
    assert_eq!(
        (middle.id, middle.name.as_deref()),
        (Some(ground.to_string()), Some("Ground"))
    );
    assert_eq!(
        (middle.point, middle.normal),
        (Some([0.0; 3]), Some([0.0, 0.0, 1.0]))
    );
    assert!(middle.distance.is_some_and(|distance| distance > 0.0));
    assert_eq!(cast(None, Some("Ground")).id, None, "past it, nothing");
    // A unit up, over only the crate.
    let above = cast(Some([50.0, 20.0]), None);
    assert_eq!(above.id, Some(crate_.to_string()));
    // A line from the crate's left to past its right hits its side, wherever the camera looks.
    let line = CastAlong::Line([-3.0, 1.2], [3.0, 1.2]);
    let side = along(line, None);
    assert_eq!(side.id, Some(crate_.to_string()));
    let near = |given: f64, want: f64| (given - want).abs() < 0.05;
    assert!(near(side.normal.expect("a hit")[0].into(), -1.0));
    let [x, _, z] = side.point.expect("a hit");
    assert!(near(x, -0.5) && z == 0.0, "{side:?}");
    assert!(near(side.distance.expect("a hit").into(), 2.5), "{side:?}");
    assert_eq!(along(line, Some("Crate")).id, None, "past it, nothing");
    let short = CastAlong::Line([-3.0, 1.2], [-1.0, 1.2]);
    assert_eq!(along(short, None).id, None, "short of it");
    let answer = |id| {
        let text =
            super::world::entity(cx.world(), cx.meshes(), id, None, None).expect("an entity");
        serde_json::from_str::<Value>(&text).expect("JSON")
    };
    let touching =
        |id: EntityId, name| json!([{"id": id.to_string(), "name": name, "sensor": false}]);
    assert_eq!(answer(crate_)["touching"], touching(ground, "Ground"));
    assert_eq!(answer(ground)["touching"], touching(crate_, "Crate"));
    let wall = answer(wall);
    assert_eq!(wall["touching"], json!([]));
    assert_eq!(
        wall["box"],
        json!({"min": [18.0, -0.5, 0.0], "max": [22.0, 0.5, 0.0]})
    );
    assert!(answer(crate_).get("box").is_none(), "nothing drawn");
}

/// A pick of a model's node is answered with the model's root.
///
/// Within the model, the pick answers the node drawn there, however deep, named as `entities` and
/// `entity` name it. Within another entity or one gone, it still gives the root. An entity in no
/// model gives itself.
#[test]
fn a_pick_within_a_model_is_answered_with_its_node_drawn_there() {
    let (mut api, session) = started("Api Picks Within");
    let mut cx = Context::seeded(12);
    // Nodes: part 0 holds 1 (named) and 2, each drawing; part 3 draws.
    let mut imported = crate::model::tests::imported();
    imported.parts[1].name = Some(std::sync::Arc::from("seat"));
    let (model, _) = crate::model::tests::added(&mut cx, "m", imported);
    let world = cx.world_mut();
    let root = model.spawn(world, Transform::IDENTITY);
    world.insert(root, Name("Model".to_owned())).expect("alive");
    let part = |world: &crate::World, n: u32| {
        let mut next = vec![root];
        while let Some(at) = next.pop() {
            let children: Vec<crate::Entity> = world.children(at).expect("alive").collect();
            let of = |child: &&crate::Entity| {
                world.get::<crate::ModelNode>(**child) == Some(&crate::ModelNode(n))
            };
            if let Some(&node) = children.iter().find(of) {
                return node;
            }
            next.extend(children);
        }
        panic!("no part {n}");
    };
    let (seat, back) = (part(world, 1), part(world, 3));
    assert_eq!(listed(cx.world(), seat).name.as_deref(), Some("seat"));
    let seat_id = cx.world().id(seat).expect("alive");
    let answered = entity(cx.world(), cx.meshes(), seat_id, None, None).expect("an entity");
    let answered: Value = serde_json::from_str(&answered).expect("JSON");
    assert_eq!(answered["name"], "seat");
    let world = cx.world_mut();
    let other = world.spawn((Transform::IDENTITY, Name("Other".to_owned())));
    let gone = world.spawn(Transform::IDENTITY);
    let id = |entity| world.id(entity).expect("alive");
    let [root, seat, back, other, gone] = [root, seat, back, other, gone].map(id);
    world
        .despawn(world.entity(gone).expect("alive"))
        .expect("despawned");
    let view = Viewport {
        origin: [0, 0],
        size: [100, 50],
    };
    let mut frame = Extracted::default();
    cx.extract(&mut frame, view);
    let client = move |mut client: Client| {
        let asks = [
            (5.0, None),
            (5.0, Some(root)),
            (5.0, Some(back)),
            (35.0, Some(seat)),
            (5.0, Some(other)),
            (5.0, Some(gone)),
            (65.0, Some(root)),
            (65.0, Some(other)),
        ];
        asks.map(|(x, within)| {
            let within = within.map(|id: EntityId| id.to_string());
            let params = json!({ "at": [x, 4.0], "within": within });
            let picked = client.call_as::<Picked>("pick", params);
            let picked = picked.expect("an answer");
            (picked.id, picked.name)
        })
    };
    // As the renderer answers: the seat draws at columns up to 30, the back's up to 60, the other
    // entity's from there.
    let mut answers = Vec::new();
    let back_frame = |api: &mut Api, cx: &mut Context, stepper: &Stepper| {
        cx.take_answers(&answers);
        api.frame_back(&mut frame, cx, stepper);
        cx.extract(&mut frame, view);
        answers.clear();
        answers.extend(frame.picks.iter().map(|pick| {
            let id = match pick.pixel[0] {
                0..30 => seat,
                30..60 => back,
                _ => other,
            };
            (pick.tag, id.get())
        }));
    };
    let picked = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        client,
        back_frame,
    );
    let answer = |id: EntityId, name: Option<&str>| (Some(id.to_string()), name.map(str::to_owned));
    // The seat by its model name; the back, unnamed, by none.
    let expected = [
        answer(root, Some("Model")),
        answer(seat, Some("seat")),
        answer(seat, Some("seat")),
        answer(back, None),
        answer(root, Some("Model")),
        answer(root, Some("Model")),
        answer(other, Some("Other")),
        answer(other, Some("Other")),
    ];
    assert_eq!(picked, expected);
}

#[test]
fn requests_parse_into_calls_or_are_refused_with_a_code() {
    let request = |method: &str, params: Value| Request {
        id: 1,
        method: method.to_owned(),
        params,
        key: None,
        again: false,
    };
    assert_eq!(parse(&request("step", Value::Null)), Ok(Call::Step(1)));
    assert_eq!(parse(&request("play", Value::Null)), Ok(Call::Play));
    assert_eq!(parse(&request("stop", json!({}))), Ok(Call::Stop));
    let set = json!({"set": {"id": "Hero", "component": "Name.0", "value": "Player"}});
    for invalid in [
        json!({"operations": [set], "if_revision": null}),
        json!({"operations": [set], "if_revision": ""}),
        json!({"operations": [set], "preview": true, "gesture": 1}),
        json!({"operations": [], "preview": true}),
        json!({"operations": [set], "expect": null}),
        json!({"operations": [set], "expect": {}}),
        json!({"operations": [set, set], "expect": {"value": "Hero"}}),
        json!({"operations": [{"delete": {"id":"Hero"}}], "expect": {"value": "Hero"}}),
        json!({"operations": [set], "play": true, "expect": {"value": "Hero", "authored": null}}),
    ] {
        let refused = parse(&request("apply", invalid.clone())).expect_err("invalid guard");
        assert_eq!(refused.code, "api.bad_params", "{invalid}");
    }
    let entities = Call::Entities {
        with: Some("Sprite".to_owned()),
        skip: 0,
        take: 100,
        fields: Vec::new(),
        from: Among::All,
        name: None,
        since: None,
        children: None,
    };
    let given = json!({"with": "Sprite"});
    assert_eq!(parse(&request("entities", given)), Ok(entities));
    assert_eq!(
        parse(&request("entities", json!({"since": 4, "children": 64}))),
        Ok(Call::Entities {
            with: None,
            skip: 0,
            take: 100,
            fields: Vec::new(),
            from: Among::All,
            name: None,
            since: Some(4),
            children: Some(64),
        })
    );
    assert_eq!(
        parse(&request("entity", json!({"id": "Hero", "children": 0}))),
        Ok(Call::Entity(Subject::Name("Hero".to_owned()), Some(0)))
    );
    for invalid in [
        json!({"since": 4, "with": "Sprite"}),
        json!({"since": 4, "roots": true}),
        json!({"since": 4, "parent": "Level"}),
        json!({"since": 4, "name": "Wall"}),
        json!({"since": 4, "fields": ["Transform"]}),
    ] {
        let refused = parse(&request("entities", invalid.clone()));
        assert!(
            refused.is_err_and(|failure| failure.code == "api.bad_params"),
            "{invalid}"
        );
    }
    // Roots or a parent's children, never both; a name's text matched in any case.
    let given = json!({"roots": true, "name": "Wall"});
    let Ok(Call::Entities { from, name, .. }) = parse(&request("entities", given)) else {
        panic!("roots parse");
    };
    assert_eq!((from, name.as_deref()), (Among::Roots, Some("wall")));
    let given = json!({"parent": "Level"});
    let Ok(Call::Entities { from, .. }) = parse(&request("entities", given)) else {
        panic!("a parent parses");
    };
    assert_eq!(from, Among::Children(Subject::Name("Level".to_owned())));
    let both = parse(&request(
        "entities",
        json!({"roots": true, "parent": "Level"}),
    ));
    assert_eq!(
        both.err().map(|failure| failure.code),
        Some("api.bad_params".to_owned())
    );
    let given = json!({"fields": ["Transform", "Sprite.rect[1]", "A.b.c"]});
    let Ok(Call::Entities { fields, .. }) = parse(&request("entities", given)) else {
        panic!("fields parse");
    };
    let split = |component: &str, path: &str| (component.to_owned(), path.to_owned());
    let expected = [
        split("Transform", ""),
        split("Sprite", "rect[1]"),
        split("A", "b.c"),
    ];
    assert_eq!(fields, expected);
    for field in ["", ".x", "Transform."] {
        let refused = parse(&request("entities", json!({"fields": [field]})));
        assert!(
            refused.is_err_and(|failure| failure.code == "api.bad_params"),
            "{field:?}"
        );
    }
    let given = json!({"node": "play", "ticks": 2});
    let press = Call::Press {
        node: "play".to_owned(),
        ui: None,
        ticks: Some(2),
    };
    assert_eq!(parse(&request("press", given)), Ok(press));
    for ticks in [0, MOST_STEPS + 1] {
        let refused = parse(&request("press", json!({"node": "play", "ticks": ticks})));
        assert!(refused.is_err_and(|failure| failure.code == "api.bad_params"));
    }
    let assets = Call::Assets {
        kind: Some(AssetKind::Model),
        skip: 2,
        take: 100,
    };
    let given = json!({"kind": "model", "skip": 2});
    assert_eq!(parse(&request("assets", given)), Ok(assets));
    assert_eq!(parse(&request("ui", Value::Null)), Ok(Call::Ui));
    assert_eq!(parse(&request("actions", Value::Null)), Ok(Call::Actions));
    assert_eq!(parse(&request("cells", json!({}))), Ok(Call::Cells));
    // As `dx tools hotpatch` prints it: string keys, the library a path from the root.
    let lib = std::env::temp_dir().join("patch.dll");
    let table = json!({
        "lib": lib,
        "map": {"4096": 8192},
        "aslr_reference": 1,
        "new_base_address": 2,
        "ifunc_count": 0,
    });
    let jump = JumpTable {
        lib,
        map: [(4096, 8192)].into_iter().collect(),
        aslr_reference: 1,
        new_base_address: 2,
        ifunc_count: 0,
    };
    let given = json!({ "table": table });
    assert_eq!(parse(&request("patch", given)), Ok(Call::Patch(jump, None)));
    let own = Call::Capture {
        probe: None,
        path: None,
        at: None,
        own: true,
        view_mode: None,
        rect: None,
        most_side: None,
        paths: None,
        bounces: None,
    };
    assert_eq!(parse(&request("capture", json!({"own": true}))), Ok(own));
    let shown = Call::Capture {
        probe: None,
        path: None,
        at: None,
        own: false,
        view_mode: Some(gg_api::ViewMode::Image("view depth".to_owned())),
        rect: None,
        most_side: None,
        paths: None,
        bounces: None,
    };
    let given = json!({"view_mode": {"image": "view depth"}});
    assert_eq!(parse(&request("capture", given)), Ok(shown));
    let probed = Call::Capture {
        probe: None,
        path: None,
        at: Some([3.0, 4.5]),
        own: false,
        view_mode: None,
        rect: None,
        most_side: None,
        paths: None,
        bounces: None,
    };
    assert_eq!(
        parse(&request("capture", json!({"at": [3, 4.5]}))),
        Ok(probed)
    );
    let given = json!({"rect": [1, 2, 30, 40], "most_side": 16});
    let Ok(Call::Capture {
        rect, most_side, ..
    }) = parse(&request("capture", given))
    else {
        panic!("a rect parses");
    };
    assert_eq!((rect, most_side), (Some([1, 2, 30, 40]), Some(16)));
    let pfm = std::env::temp_dir().join("light.pfm");
    let given = json!({"path": pfm, "view_mode": "path_traced", "paths": 4096, "bounces": 0});
    let Ok(Call::Capture { paths, bounces, .. }) = parse(&request("capture", given)) else {
        panic!("light of paths traced parses");
    };
    assert_eq!((paths, bounces), (Some(4096), Some(0)));
    for given in [
        json!({"rect": [1, 2, 0, 40]}),
        json!({"most_side": 0}),
        json!({"probe": "pick"}),
        json!({"probe": "view", "at": [0, 0], "most_side": 1}),
        // Light is of the whole view, as a PFM, and an image isn't light.
        json!({"path": pfm, "at": [0, 0]}),
        json!({"path": pfm, "rect": [0, 0, 8, 8]}),
        json!({"path": pfm, "most_side": 8}),
        json!({"path": pfm, "view_mode": {"image": "view depth"}}),
        json!({"paths": 0}),
        json!({"bounces": 1}),
        json!({"bounces": 1, "view_mode": "roughness"}),
        json!({"bounces": 65, "view_mode": "path_traced"}),
    ] {
        let refused = parse(&request("capture", given.clone())).err();
        assert_eq!(
            refused.map(|failure| failure.code).as_deref(),
            Some("api.bad_params"),
            "{given}"
        );
    }
    // `types` takes names and whether docs come, or nothing.
    let types = parse(&request("types", Value::Null));
    assert_eq!(types, Ok(Call::Types(gg_api::Describe::default())));
    let given = json!({"names": ["Transform"], "docs": false});
    let Ok(Call::Types(asked)) = parse(&request("types", given)) else {
        panic!("types parse");
    };
    assert_eq!(
        (asked.names, asked.docs),
        (vec!["Transform".to_owned()], false)
    );
    let pick = parse(&request("pick", json!({"at": [3, 4.5]})));
    assert_eq!(pick, Ok(Call::Pick([3.0, 4.5], None)));
    assert_eq!(
        parse(&request("cast", Value::Null)),
        Ok(Call::Cast(CastAlong::View(None), None))
    );
    let cast = json!({"at": [3, 4.5], "exclude": "Hero"});
    let hero = Some(Subject::Name("Hero".to_owned()));
    assert_eq!(
        parse(&request("cast", cast)),
        Ok(Call::Cast(CastAlong::View(Some([3.0, 4.5])), hero))
    );
    let line = json!({"from": [0, 1], "to": [-2.5, 1]});
    assert_eq!(
        parse(&request("cast", line)),
        Ok(Call::Cast(CastAlong::Line([0.0, 1.0], [-2.5, 1.0]), None))
    );
    let target = |given| match parse(&request("world_to_screen", given)) {
        Ok(Call::WorldToScreen(target)) => Some(target),
        _ => None,
    };
    let entity = super::parse::WorldToScreenTarget::Entity(Subject::Name("Hero".to_owned()));
    assert_eq!(target(json!({"entity": "Hero"})), Some(entity));
    let point = super::parse::WorldToScreenTarget::Point([1.0, 2.0, 3.0]);
    assert_eq!(target(json!({"point": [1, 2, 3]})), Some(point));
    let within = json!({"at": [3, 4.5], "within": "00000000000000ff"});
    let id = Subject::Id("00000000000000ff".parse().expect("an ID"));
    assert_eq!(
        parse(&request("pick", within)),
        Ok(Call::Pick([3.0, 4.5], Some(id)))
    );
    let within = json!({"at": [3, 4.5], "within": "Hero"});
    assert_eq!(
        parse(&request("pick", within)),
        Ok(Call::Pick(
            [3.0, 4.5],
            Some(Subject::Name("Hero".to_owned()))
        ))
    );
    let saved = |path: Option<&str>| {
        Ok(Call::SavePrefab {
            id: Subject::Id("00000000000000ff".parse().expect("an ID")),
            path: path.map(PathBuf::from),
        })
    };
    let given = json!({"id": "00000000000000ff"});
    assert_eq!(parse(&request("save_prefab", given)), saved(None));
    let given = json!({"id": "00000000000000ff", "path": "prefabs/Lamp.PREFAB"});
    assert_eq!(
        parse(&request("save_prefab", given)),
        saved(Some("prefabs/Lamp.PREFAB"))
    );
    for (params, code) in [
        (
            json!({"id": "00000000000000ff", "path": "lamp.ron"}),
            "api.bad_params",
        ),
        (json!({"path": "lamp.prefab"}), "api.bad_params"),
    ] {
        let refused = parse(&request("save_prefab", params.clone())).err();
        assert_eq!(
            refused.map(|failure| failure.code),
            Some(code.to_owned()),
            "{params}"
        );
    }
    let scene = |action, path: Option<&str>, discard, replace| {
        let path = path.map(PathBuf::from);
        Ok(Call::Scene(Scene {
            action,
            path,
            discard,
            replace,
        }))
    };
    for (params, call) in [
        (
            json!({"action": "new"}),
            scene(SceneAction::New, None, false, false),
        ),
        (
            json!({"action": "new", "discard": true}),
            scene(SceneAction::New, None, true, false),
        ),
        (
            json!({"action": "open", "path": "scenes/Level2.RON", "discard": true}),
            scene(SceneAction::Open, Some("scenes/Level2.RON"), true, false),
        ),
        (
            json!({"action": "save"}),
            scene(SceneAction::Save, None, false, false),
        ),
        (
            json!({"action": "save", "path": "scenes/level2.ron", "replace": true}),
            scene(SceneAction::Save, Some("scenes/level2.ron"), false, true),
        ),
    ] {
        assert_eq!(parse(&request("scene", params.clone())), call, "{params}");
    }
    assert_eq!(
        parse(&request("viewport", Value::Null)),
        Ok(Call::Viewport(gg_api::ViewportSettings::default())),
        "reads"
    );
    let viewpoint = |rotation: [f32; 4], projection: Value| json!({"position": [0, 0, 0], "rotation": rotation, "projection": projection});
    let orthographic = json!({"Orthographic": {"height": 2, "near": -1, "far": 1}});
    let turned = viewpoint([0.0, 0.0, 3.0, 4.0], orthographic.clone());
    let Ok(Call::Viewport(settings)) = parse(&request("viewport", json!({ "viewpoint": turned })))
    else {
        panic!("a viewport");
    };
    let rotation = settings
        .viewpoint
        .flatten()
        .map(|viewpoint| viewpoint.rotation);
    assert_eq!(rotation, Some([0.0, 0.0, 0.6, 0.8]), "normalized");
    let outline = |ids: &[&str], color: [f32; 4], width: f32| json!({"outline": {"ids": ids, "color": color, "width": width}});
    let id = "5f3a9c0e12b47d68";
    let half = json!({"table": {"lib": "patch.dll"}});
    let refused = parse(&request("patch", half.clone())).err();
    let message = refused.map(|failure| failure.message).unwrap_or_default();
    assert!(message.contains("`map`"), "says what's missing: {message}");
    let extra = json!({"table": table, "lib": "x"});
    let mut relative = table.clone();
    relative["lib"] = json!("patch.dll");
    for (method, params, code) in [
        ("status", json!({"x": 1}), "api.bad_params"),
        ("stop", json!({"x": 1}), "api.bad_params"),
        ("step", json!({"ticks": 0}), "api.bad_params"),
        ("step", json!({"ticks": 10_001}), "api.bad_params"),
        ("step", json!({"tick": 2}), "api.bad_params"),
        ("capture", json!({"path": "relative.png"}), "api.bad_params"),
        ("spectrogram", json!({}), "api.bad_params"),
        (
            "spectrogram",
            json!({"sound": "a.wav", "path": "relative.png"}),
            "api.bad_params",
        ),
        (
            "spectrogram",
            json!({"sound": "a.wav", "width": 0}),
            "api.bad_params",
        ),
        (
            "spectrogram",
            json!({"sound": "a.wav", "height": 2049}),
            "api.bad_params",
        ),
        (
            "spectrogram",
            json!({"sound": "a.wav", "seconds": [1.0, 0.5]}),
            "api.bad_params",
        ),
        (
            "spectrogram",
            json!({"sound": "a.wav", "hz": [0.0, 1000.0]}),
            "api.bad_params",
        ),
        ("fit_sound", json!({"sound": "a.wav"}), "api.bad_params"),
        (
            "fit_sound",
            json!({"sound": "a.wav", "path": "a.wav"}),
            "api.bad_params",
        ),
        (
            "fit_sound",
            json!({"sound": "a.wav", "path": "a.sound", "tones": 30, "bands": 3}),
            "api.bad_params",
        ),
        ("capture", json!({"bare": true}), "api.bad_params"),
        ("capture", json!({"at": [-1, 0]}), "api.bad_params"),
        ("capture", json!({"at": [0, -0.5]}), "api.bad_params"),
        // An image's name, empty or longer than names are.
        (
            "capture",
            json!({"view_mode": {"image": "x".repeat(gg_api::MOST_IMAGE_NAME + 1)}}),
            "api.bad_params",
        ),
        (
            "viewport",
            json!({"view_mode": {"image": ""}}),
            "api.bad_params",
        ),
        ("viewport", json!({"view_mode": "albedo"}), "api.bad_params"),
        (
            "overlays",
            json!({"on": ["a"], "off": ["A"]}),
            "api.bad_params",
        ),
        ("overlays", json!({"on": [""]}), "api.bad_params"),
        (
            "overlays",
            json!({"view_mode": "path_traced"}),
            "api.bad_params",
        ),
        (
            "overlays",
            json!({"view_mode": {"image": "view depth"}}),
            "api.bad_params",
        ),
        ("overlays", json!({"shown": true}), "api.bad_params"),
        ("scene", Value::Null, "api.bad_params"),
        ("scene", json!({"action": "close"}), "api.bad_params"),
        ("scene", json!({"action": "open"}), "api.bad_params"),
        (
            "scene",
            json!({"action": "new", "path": "scenes/a.ron"}),
            "api.bad_params",
        ),
        (
            "scene",
            json!({"action": "save", "discard": true}),
            "api.bad_params",
        ),
        (
            "scene",
            json!({"action": "save", "replace": true}),
            "api.bad_params",
        ),
        (
            "scene",
            json!({"action": "open", "path": "scenes/a.txt"}),
            "api.bad_params",
        ),
        (
            "scene",
            json!({"action": "save", "path": "scenes/ron"}),
            "api.bad_params",
        ),
        ("view", json!({"memory": 3}), "api.bad_params"),
        // A viewpoint with a zero-length rotation, a position that isn't three numbers, or that
        // can't project; an outline of no ID, a non-finite color, or no width.
        (
            "viewport",
            json!({"viewpoint": viewpoint([0.0; 4], orthographic.clone())}),
            "api.bad_params",
        ),
        (
            "viewport",
            json!({"viewpoint": {"position": [1, 0], "rotation": [0, 0, 0, 1],
                "projection": orthographic.clone()}}),
            "api.bad_params",
        ),
        (
            "viewport",
            json!({"viewpoint": viewpoint([0.0, 0.0, 0.0, 1.0],
                json!({"Perspective": {"fov": 4, "near": 0.1}}))}),
            "api.bad_params",
        ),
        (
            "viewport",
            outline(&[id, "5F3A9C0E12B47D68"], [1.0; 4], 2.0),
            "api.bad_params",
        ),
        (
            "viewport",
            json!({"outline": {"ids": [id], "color": [1e39, 0, 0, 1], "width": 2}}),
            "api.bad_params",
        ),
        ("viewport", outline(&[id], [1.0; 4], 0.0), "api.bad_params"),
        ("viewport", json!({"grid": "xw"}), "api.bad_params"),
        // A render scale under the least, past 1, or not a number.
        ("viewport", json!({"render_scale": 0.0}), "api.bad_params"),
        ("viewport", json!({"render_scale": 0.24}), "api.bad_params"),
        ("viewport", json!({"render_scale": 1.01}), "api.bad_params"),
        ("viewport", json!({"render_scale": -0.5}), "api.bad_params"),
        ("viewport", json!({"render_scale": 1e39}), "api.bad_params"),
        (
            "viewport",
            json!({"render_scale": "half"}),
            "api.bad_params",
        ),
        ("pick", Value::Null, "api.bad_params"),
        ("pick", json!({"at": [1]}), "api.bad_params"),
        ("cast", json!({"at": [1]}), "api.bad_params"),
        ("cast", json!({"within": "Hero"}), "api.bad_params"),
        ("cast", json!({"from": [0, 1]}), "api.bad_params"),
        (
            "cast",
            json!({"from": [0, 1], "to": [0, 1]}),
            "api.bad_params",
        ),
        (
            "cast",
            json!({"at": [3, 4], "from": [0, 1], "to": [2, 1]}),
            "api.bad_params",
        ),
        ("world_to_screen", Value::Null, "api.bad_params"),
        (
            "world_to_screen",
            json!({"point": [1, 2]}),
            "api.bad_params",
        ),
        (
            "world_to_screen",
            json!({"entity": "Hero", "point": [1, 2, 3]}),
            "api.bad_params",
        ),
        ("images", json!({"all": true}), "api.bad_params"),
        ("input", Value::Null, "api.bad_params"),
        (
            "input",
            json!({"events": [{"key": {"key": "W", "pressed": true}}]}),
            "api.bad_params",
        ),
        ("entities", json!({"take": 10_001}), "api.bad_params"),
        ("assets", json!({"take": 10_001}), "api.bad_params"),
        ("assets", json!({"kind": "sound"}), "api.bad_params"),
        ("ui", json!({"name": "menu"}), "api.bad_params"),
        ("patch", Value::Null, "api.bad_params"),
        ("patch", json!({ "table": relative }), "api.bad_params"),
        ("patch", extra, "api.bad_params"),
        ("patch", half, "api.bad_params"),
        ("hello", json!({"token": "x"}), "api.bad_request"),
        ("prove", json!({"proof": "x"}), "api.bad_request"),
        ("bogus", Value::Null, "api.unknown_method"),
    ] {
        let refused = parse(&request(method, params)).err();
        let refused = refused.map(|failure| failure.code);
        assert_eq!(refused.as_deref(), Some(code), "{method}");
    }
}

/// Collect the parser's method names without depending on formatting or matching nested arms.
fn parsed_methods() -> Vec<String> {
    use syn::{Expr, Item, Lit, Pat, Stmt};

    fn collect(pattern: &Pat, names: &mut Vec<String>) {
        match pattern {
            Pat::Lit(literal) if let Lit::Str(name) = &literal.lit => names.push(name.value()),
            Pat::Or(either) => {
                for case in &either.cases {
                    collect(case, names);
                }
            }
            Pat::Paren(inner) => collect(&inner.pat, names),
            Pat::Wild(_) => {}
            _ => panic!("expected method names or the unknown-method fallback"),
        }
    }

    let source = syn::parse_file(include_str!("parse.rs")).expect("the parser");
    for item in source.items {
        if let Item::Fn(function) = item
            && function.sig.ident == "parse"
        {
            for statement in function.block.stmts {
                let expression = match &statement {
                    Stmt::Local(local) => local.init.as_ref().map(|init| init.expr.as_ref()),
                    Stmt::Expr(expr, _) => Some(expr),
                    _ => None,
                };
                if let Some(Expr::Match(dispatch)) = expression
                    && let Expr::Path(subject) = dispatch.expr.as_ref()
                    && subject.path.is_ident("method")
                {
                    let mut names = Vec::new();
                    for arm in &dispatch.arms {
                        collect(&arm.pat, &mut names);
                    }
                    return names;
                }
            }
        }
    }
    panic!("missing method dispatch in parse")
}

/// Each listed method reaches its handler. Every handler belongs to the protocol.
#[test]
fn each_method_is_listed_and_each_one_listed_is_answered() {
    let (_api, session) = started("Api Methods");
    let (stream, mut answers) = said_hello(&session);
    for method in METHODS {
        // No method accepts a string, so the main loop needn't serve a frame.
        let answer = said(&stream, &mut answers, method, json!("none"));
        let expected = match method {
            "hello" | "prove" => "api.bad_request",
            _ => "api.bad_params",
        };
        assert_eq!(answer.error.expect(method).code, expected, "{method}");
    }
    let mut named = parsed_methods();
    named.extend(OWN.map(String::from));
    named.sort_unstable();
    let mut methods = METHODS;
    methods.sort_unstable();
    assert_eq!(
        named, methods,
        "each method once, as the parser or the connection answers it"
    );
}

/// Dropping the connection that asked for `view` stops publishing and clears frame pacing.
///
/// If a second connection takes over the view before the first closes, the first's close leaves the
/// second's view publishing until the second closes too.
#[test]
fn a_disconnecting_viewer_stops_publishing_the_view() {
    let (mut api, session) = started("Api View Disconnect");
    let mut cx = Context::seeded(14);
    let mut stepper = Stepper::default();
    let mut frame = Extracted::default();
    let reader = gg_api::view::Reader::create(8, 4).expect("memory for the view");
    let memory = json!({"memory": reader.name()});

    let first_memory = memory.clone();
    let viewer = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session.clone(),
        move |mut client: Client| {
            client
                .call("view", first_memory)
                .expect("the view published");
            client
        },
        |api, cx, stepper| api.frame_back(&mut frame, cx, stepper),
    );
    assert!(frame.dev.publish.is_some());
    assert_eq!(api.handing(), Some(1));

    drop(viewer);
    let start = Instant::now();
    while frame.dev.publish.is_some() {
        assert!(start.elapsed() < DEADLINE, "disconnect never cleared view");
        api.serve(&mut cx, &mut Stack::default(), &mut stepper);
        api.frame_back(&mut frame, &cx, &stepper);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(api.handing(), None);

    // Takeover: a second viewer claiming the same memory survives the first viewer's disconnect.
    let m1 = memory.clone();
    let first = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session.clone(),
        move |mut client: Client| {
            client.call("view", m1).expect("first published");
            client
        },
        |api, cx, stepper| api.frame_back(&mut frame, cx, stepper),
    );
    let second = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session.clone(),
        move |mut client: Client| {
            client.call("view", memory).expect("second took over");
            client
        },
        |api, cx, stepper| api.frame_back(&mut frame, cx, stepper),
    );
    drop(first);
    serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        |mut client: Client| {
            let _: Status = client.call_as("status", ()).expect("status");
        },
        |api, cx, stepper| api.frame_back(&mut frame, cx, stepper),
    );
    assert!(frame.dev.publish.is_some(), "second viewer still owns view");

    drop(second);
    let start = Instant::now();
    while frame.dev.publish.is_some() {
        assert!(
            start.elapsed() < DEADLINE,
            "second disconnect never cleared view"
        );
        api.serve(&mut cx, &mut Stack::default(), &mut stepper);
        api.frame_back(&mut frame, &cx, &stepper);
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(api.handing(), None);
    drop(reader);
}

/// Live connections granted narrow capabilities cannot probe entity names or read privileged cached
/// answers by sharing a request key.
#[test]
fn narrow_grants_cannot_probe_names_or_read_cached_answers_across_params() {
    let (mut api, session) = started("Api Keyed Isolation");
    let mut cx = Context::seeded(15);
    let hero = cx.world_mut().spawn((
        Transform {
            translation: DVec3::new(4.0, 5.0, 6.0),
            ..Transform::IDENTITY
        },
        Sprite::default(),
        Name("SecretHero".to_owned()),
    ));
    let hero_id = cx.world().id(hero).expect("alive");
    let hero_str = hero_id.to_string();
    let view = Viewport {
        origin: [0, 0],
        size: [100, 50],
    };
    let mut frame = Extracted::default();
    cx.extract(&mut frame, view);
    let mut stepper = Stepper::default();
    let other = session.clone();

    let client = move |mut full: Client| {
        // Privileged client caches a `Sprite` read under key `shared-get` and a named `pick` under
        // `shared-pick`.
        let sprite = full
            .call_keyed(
                "get",
                json!({"id": &hero_str, "component": "Sprite"}),
                Some("shared-get"),
            )
            .expect("full reads Sprite");
        let named_pick: Picked = serde_json::from_str(
            full.call_keyed("pick", json!({"at": [10.0, 10.0]}), Some("shared-pick"))
                .expect("full picks")
                .get(),
        )
        .expect("a pick");

        let mut reader = Client::connect_granted(
            &other,
            "narrow",
            Some(vec!["read:Transform".to_owned(), "view".to_owned()]),
            DEADLINE,
        )
        .expect("narrow connects");

        // `get(Transform)` by ID succeeds and does NOT return the cached `Sprite` value!
        let transform = reader
            .call_keyed(
                "get",
                json!({"id": &hero_str, "component": "Transform"}),
                Some("shared-get"),
            )
            .expect("narrow reads Transform by ID");

        // `get(Transform)` by `Subject::Name` fails with `api.ungranted` without `read:Name`.
        let by_name = reader
            .call("get", json!({"id": "SecretHero", "component": "Transform"}))
            .expect_err("probing name denied");

        // `pick` without `read:Name` reusing `shared-pick` gets redacted names, not `full`'s.
        let unnamed_pick: Picked = serde_json::from_str(
            reader
                .call_keyed("pick", json!({"at": [10.0, 10.0]}), Some("shared-pick"))
                .expect("narrow picks")
                .get(),
        )
        .expect("a pick");

        (
            sprite.get().to_owned(),
            transform.get().to_owned(),
            by_name.code,
            named_pick.name,
            unnamed_pick.id,
            unnamed_pick.name,
        )
    };

    let mut answers = Vec::new();
    let back = |api: &mut Api, cx: &mut Context, stepper: &Stepper| {
        cx.take_answers(&answers);
        api.frame_back(&mut frame, cx, stepper);
        cx.extract(&mut frame, view);
        answers.clear();
        answers.extend(frame.picks.iter().map(|pick| (pick.tag, hero_id.get())));
    };

    let (sprite, transform, by_name_code, named_pick, unnamed_id, unnamed_name) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut stepper,
        session,
        client,
        back,
    );
    assert_ne!(sprite, transform);
    assert!(transform.contains("translation"), "{transform}");
    assert_eq!(by_name_code, "api.ungranted");
    assert_eq!(named_pick.as_deref(), Some("SecretHero"));
    assert_eq!(unnamed_id.as_deref(), Some(hero_id.to_string().as_str()));
    assert_eq!(unnamed_name, None);
}

/// An `input`-only connection cannot step a paused simulation via `input` waits/`hold` or `press`
/// `ticks`, while plain `input` and plain `press` still succeed.
#[test]
fn an_input_only_grant_cannot_step_a_paused_simulation_via_hold_wait_or_press_ticks() {
    let scratch = Scratch::new("api-input-play-grant");
    fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("menu.ui");
    let file = r#"
        style wide { width: 400; height: 80 }
        column {
            button play { style: wide }
        }
    "#;
    fs::write(&path, file).expect("written");
    let (mut api, session) = started("Api Input Play Grant");
    let mut cx = Context::seeded(5);
    let ui = cx.add_ui("menu", &path).expect("added");
    let pressed = Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut stack = Stack::default();
    stack.push_layer(Menu {
        ui,
        pressed: pressed.clone(),
    });
    let view = Viewport {
        origin: [0, 0],
        size: [1920, 1080],
    };
    let mut stepper = Stepper::default();
    let other = session.clone();

    let client = move |mut full: Client| {
        let paused: Status = full.call_as("pause", ()).expect("paused");
        let grant = Some(vec!["input".to_owned()]);
        let mut input_only =
            Client::connect_granted(&other, "input-only", grant, DEADLINE).expect("connects");

        let hold_err = input_only
            .call("input", json!({"events": ["cursor_left"], "hold": 3}))
            .expect_err("hold needs play");
        let wait_err = input_only
            .call("input", json!({"events": [{"wait": 3}]}))
            .expect_err("wait needs play");
        let press_ticks_err = input_only
            .call("press", json!({"node": "play", "ui": "menu", "ticks": 3}))
            .expect_err("press with ticks needs play");

        let plain_input: gg_api::Handed = input_only
            .call_as("input", json!({"events": ["cursor_left"]}))
            .expect("plain input allowed");
        let plain_press: gg_api::Pressed = input_only
            .call_as("press", json!({"node": "play", "ui": "menu"}))
            .expect("plain press allowed");

        let after: Status = full.call_as("status", ()).expect("status after");
        (
            paused.ticks,
            after.ticks,
            hold_err,
            wait_err,
            press_ticks_err,
            plain_input,
            plain_press,
        )
    };

    let (before, after, hold_err, wait_err, press_ticks_err, _plain_input, plain_press) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, cx, _| {
            ui.draw(cx);
            cx.extract(&mut Extracted::default(), view);
        },
    );
    assert_eq!(after, before, "paused simulation must not advance");
    for err in [&hold_err, &wait_err, &press_ticks_err] {
        assert_eq!(err.code, "api.ungranted", "{err:?}");
        assert!(err.message.contains("`play`"), "{err:?}");
    }
    assert_eq!(plain_press.node, "play");
    assert_eq!(*pressed.borrow(), ["play"]);
}

/// `spectrogram` requires `files`, and `spectrogram`, `fit_sound`, and `refine_sound` confine all
/// asset paths and `.sound` `Layer::Recording` references inside the project's asset root.
#[test]
fn spectrogram_fit_and_refine_require_files_and_confine_paths_to_the_asset_root() {
    let (mut api, session) = started("Api Sound Confine");
    let dir = Scratch::new("api-sound-confine");
    let root = dir.0.join("root");
    let sounds = root.join("sounds");
    fs::create_dir_all(&sounds).expect("sounds dir");

    let samples: Vec<i16> = (0..4_800)
        .map(|at| if at % 48 < 24 { 8_000 } else { -8_000 })
        .collect();
    let wav = crate::audio::tests::wav(&samples);
    let outside_wav = dir.0.join("outside.wav");
    fs::write(&outside_wav, &wav).expect("outside wav");
    fs::write(sounds.join("ok.wav"), &wav).expect("inside wav");

    let escape_rel = "Sound(seconds: 0.1, layers: [Recording(file: \"../../outside.wav\")])";
    fs::write(sounds.join("escape_rel.sound"), escape_rel).expect("escape_rel");
    let escape_abs = format!(
        "Sound(seconds: 0.1, layers: [Recording(file: {:?})])",
        outside_wav.to_string_lossy()
    );
    fs::write(sounds.join("escape_abs.sound"), escape_abs).expect("escape_abs");
    let outside_sound = dir.0.join("escape-out.sound");

    let mut cx = Context::seeded(2).root(root.clone());
    let other = session.clone();
    let outside_wav_arg = outside_wav.clone();
    let client = move |mut full: Client| {
        let grant = Some(vec!["read".to_owned()]);
        let mut reader =
            Client::connect_granted(&other, "read-only", grant, DEADLINE).expect("connects");
        let no_files = reader
            .call("spectrogram", json!({"sound": "sounds/ok.wav"}))
            .expect_err("spectrogram requires files");

        let cases = [
            ("spectrogram", json!({"sound": "../outside.wav"})),
            ("spectrogram", json!({"sound": outside_wav_arg})),
            (
                "spectrogram",
                json!({"sound": "sounds/ok.wav", "against": "../outside.wav"}),
            ),
            ("spectrogram", json!({"sound": "sounds/escape_rel.sound"})),
            ("spectrogram", json!({"sound": "sounds/escape_abs.sound"})),
            (
                "fit_sound",
                json!({"sound": "../outside.wav", "path": "sounds/out.sound"}),
            ),
            (
                "fit_sound",
                json!({"sound": "sounds/ok.wav", "path": "../escape-out.sound"}),
            ),
            (
                "refine_sound",
                json!({
                    "sound": "sounds/escape_rel.sound",
                    "against": "sounds/ok.wav",
                    "path": "sounds/out.sound",
                    "tries": 1,
                }),
            ),
            (
                "refine_sound",
                json!({
                    "sound": "sounds/escape_rel.sound",
                    "against": "../outside.wav",
                    "path": "sounds/out.sound",
                    "tries": 1,
                }),
            ),
            (
                "refine_sound",
                json!({
                    "sound": "sounds/escape_rel.sound",
                    "against": "sounds/ok.wav",
                    "path": "../escape-out.sound",
                    "tries": 1,
                }),
            ),
        ];
        let refused: Vec<(String, String)> = cases
            .into_iter()
            .map(|(method, params)| {
                let err = full.call(method, params).expect_err("must be confined");
                (method.to_owned(), err.code)
            })
            .collect();
        (no_files, refused)
    };

    let (no_files, refused) = serving(
        &mut api,
        &mut cx,
        &mut Stack::default(),
        &mut Stepper::default(),
        session,
        client,
        |_, _, _| {},
    );
    assert_eq!(no_files.code, "api.ungranted", "{no_files:?}");
    assert!(no_files.message.contains("`files`"), "{no_files:?}");
    for (method, code) in refused {
        assert_eq!(code, "asset.outside_root", "{method}");
    }
    assert!(!outside_sound.exists());
    assert!(!root.join("sounds/out.sound").exists());
}

/// An `ActionKind::Point` action resolves through `world_to_screen` and requires `view`, both for
/// immediate `input` and held `input`, without leaking cached keyed answers across `view` grants.
#[test]
fn a_point_action_requires_the_view_grant() {
    use std::f32::consts::FRAC_PI_2;

    use gg_core::math::Quat;
    use gg_renderer::Projection;

    let (mut api, session) = started("Api Point Grant");
    let mut cx = Context::seeded(5);
    let mut stack = Stack::default();
    let mut actions = crate::Actions::default();
    actions
        .bind_all([
            (Act::Move, crate::Binding::Pointer),
            (
                Act::Jump,
                crate::Binding::Button(crate::Source::Key(Key::Space)),
            ),
        ])
        .expect("bound");
    stack.push_layer(Controlled {
        actions,
        changes: Rc::default(),
    });
    let viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 10.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Perspective {
            fov: FRAC_PI_2,
            near: 0.1,
        },
    };
    let view = Viewport {
        origin: [10, 20],
        size: [100, 50],
    };
    let mut stepper = Stepper::default();
    let other = session.clone();

    let client = move |mut full: Client| {
        let point_params = json!({"events": [{"action": {"name": "Move", "value": [3.5, -4.5]}}]});
        let mut viewer = Client::connect_granted(
            &other,
            "viewer",
            Some(vec!["input".to_owned(), "view".to_owned()]),
            DEADLINE,
        )
        .expect("viewer connects");
        viewer
            .call_keyed("input", point_params.clone(), Some("point-k"))
            .expect("input+view can invoke point action");

        let grant = Some(vec!["input".to_owned()]);
        let mut input_only =
            Client::connect_granted(&other, "input-only", grant, DEADLINE).expect("connects");
        let cached_err = input_only
            .call_keyed("input", point_params, Some("point-k"))
            .expect_err("input-only must not bypass view via cached key");

        let batch_err = input_only
            .call(
                "input",
                json!({
                    "events": [
                        {"key": {"key": "Space", "pressed": true}},
                        {"action": {"name": "Move", "value": [3.5, -4.5]}},
                    ]
                }),
            )
            .expect_err("batch containing point action requires view");
        let after_batch: Status = full.call_as("status", ()).expect("status");

        let mut input_play = Client::connect_granted(
            &other,
            "input-play",
            Some(vec!["input".to_owned(), "play".to_owned()]),
            DEADLINE,
        )
        .expect("input+play connects");
        let held_err = input_play
            .call(
                "input",
                json!({
                    "events": [{"action": {"name": "Move", "value": [3.5, -4.5]}}],
                    "hold": 2,
                }),
            )
            .expect_err("held point action still requires view");

        let button_ok: gg_api::Handed = input_only
            .call_as("input", json!({"events": [{"action": {"name": "Jump"}}]}))
            .expect("non-point action works with input-only");

        (cached_err, batch_err, after_batch.held, held_err, button_ok)
    };

    let (cached_err, batch_err, held_after_batch, held_err, button_ok) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, cx, _| {
            cx.set_viewpoint(viewpoint);
            cx.extract(&mut Extracted::default(), view);
        },
    );
    for err in [&cached_err, &batch_err, &held_err] {
        assert_eq!(err.code, "api.ungranted", "{err:?}");
        assert!(err.message.contains("`view`"), "{err:?}");
    }
    assert!(
        held_after_batch.is_empty(),
        "denied batch must hand no preceding events: {held_after_batch:?}"
    );
    assert_eq!(button_ok.held, ["Space"]);
}

/// While stopped, `input` from the `"editor"` client is dropped without reaching the layers,
/// whereas non-editor clients (such as CLI/MCP `"test"`) still deliver input while stopped.
#[test]
fn editor_input_is_dropped_while_stopped_but_other_clients_still_deliver() {
    let (mut api, session) = started("Api Editor Stopped Input");
    let mut cx = Context::seeded(1);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("attached");
    let mut stepper = Stepper::default();
    stepper.stop();
    let other = session.clone();

    let (editor_stopped, cli_stopped, editor_playing) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        move |mut cli| {
            let mut editor = Client::connect(&other, "editor", DEADLINE).expect("editor connects");
            let press_w = json!({"events": [{"key": {"key": "KeyW", "pressed": true}}]});
            let press_d = json!({"events": [{"key": {"key": "KeyD", "pressed": true}}]});
            let editor_stopped: gg_api::Handed = editor
                .call_as("input", press_w.clone())
                .expect("editor input answered");
            let cli_stopped: gg_api::Handed =
                cli.call_as("input", press_d).expect("cli input answered");
            cli.call("play", Value::Null).expect("play");
            let editor_playing: gg_api::Handed = editor
                .call_as("input", press_w)
                .expect("editor input while playing");
            (editor_stopped, cli_stopped, editor_playing)
        },
        |_, _, _| {},
    );
    assert!(
        editor_stopped.held.is_empty(),
        "editor press while stopped must be dropped: {editor_stopped:?}"
    );
    assert!(editor_stopped.already_down.is_empty());
    assert_eq!(
        cli_stopped.held,
        ["KeyD"],
        "non-editor client still delivers while stopped"
    );
    assert!(
        editor_playing.held.contains(&"KeyW".to_owned()),
        "editor delivers once playing: {editor_playing:?}"
    );
}

/// While stopped, `"editor"` drops new presses but still delivers release events and
/// `Focused(false)` so keys and buttons held before Stop never stay stuck across Stop -> Play.
#[test]
fn editor_releases_and_unfocus_still_deliver_while_stopped() {
    let (mut api, session) = started("Api Editor Stopped Releases");
    let mut cx = Context::seeded(1);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("attached");
    let mut stepper = Stepper::default();
    let other = session.clone();

    let (while_playing, after_release, after_unfocus, after_play) = serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        move |mut cli| {
            let mut editor = Client::connect(&other, "editor", DEADLINE).expect("editor connects");
            let while_playing: gg_api::Handed = editor
                .call_as(
                    "input",
                    json!({"events": [
                        {"key": {"key": "KeyA", "pressed": true}},
                        {"key": {"key": "KeyB", "pressed": true}},
                        {"button": {"button": "left", "pressed": true}},
                    ]}),
                )
                .expect("presses while playing");
            cli.call("stop", Value::Null).expect("stop");
            // New press (`KeyC`) must drop, while explicit key/button releases must still deliver.
            let after_release: gg_api::Handed = editor
                .call_as(
                    "input",
                    json!({"events": [
                        {"key": {"key": "KeyC", "pressed": true}},
                        {"key": {"key": "KeyA", "pressed": false}},
                        {"button": {"button": "left", "pressed": false}},
                    ]}),
                )
                .expect("releases while stopped");
            // New press (`KeyW`) must drop, while `Focused(false)` clears remaining held `KeyB`.
            let after_unfocus: gg_api::Handed = editor
                .call_as(
                    "input",
                    json!({"events": [
                        {"key": {"key": "KeyW", "pressed": true}},
                        {"focused": false},
                    ]}),
                )
                .expect("unfocus while stopped");
            cli.call("play", Value::Null).expect("play");
            let after_play: gg_api::Handed = editor
                .call_as("input", json!({"events": []}))
                .expect("empty input after play");
            (while_playing, after_release, after_unfocus, after_play)
        },
        |_, _, _| {},
    );
    assert_eq!(while_playing.held, ["KeyA", "KeyB", "mouse left"]);
    assert_eq!(
        after_release.held,
        ["KeyB"],
        "KeyC press dropped; KeyA and mouse left released: {after_release:?}"
    );
    assert!(
        after_unfocus.held.is_empty(),
        "KeyW press dropped; Focused(false) cleared KeyB: {after_unfocus:?}"
    );
    assert!(
        after_play.held.is_empty(),
        "no key or button stuck after Play: {after_play:?}"
    );
    for key in [Key::KeyA, Key::KeyB, Key::KeyC, Key::KeyW] {
        assert!(!cx.raw_input().key_down(key), "{key:?} must not be stuck");
    }
    assert!(!cx.raw_input().button_down(MouseButton::Left));
}

/// `serve_paused` (minimized window) accepts a `patch` with `restart`, writes the snapshot, and
/// exposes `api.take_restart()` rather than refusing it for paused frames.
#[test]
fn serve_paused_accepts_restart_in_place() {
    let dir = Scratch::new("api-paused-restart");
    std::fs::create_dir_all(&dir.0).expect("scratch dir");
    let (mut api, session) = started("Api Paused Restart");
    api.written.hot = true;
    let path = dir.0.join("minimized.snapshot");
    let lib = dir.0.join("patch.dylib");
    let ask_path = path.clone();
    let table = json!({
        "lib": lib,
        "map": {},
        "aslr_reference": 0x1000,
        "new_base_address": 0x2000,
        "ifunc_count": 0,
    });
    let mut cx = Context::seeded(7);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    stepper.start_at(5);

    let handle = std::thread::spawn(move || {
        let mut client = Client::connect(&session, "test", DEADLINE).expect("connects");
        client.call_as::<gg_api::Patched>("patch", json!({ "table": table, "restart": ask_path }))
    });

    let mut held = None;
    let deadline = std::time::Instant::now() + DEADLINE;
    while !handle.is_finished() {
        assert!(std::time::Instant::now() < deadline, "timed out");
        assert!(!api.serve_paused(&mut cx, &mut stack, &mut stepper));
        if let Some(restart) = api.take_restart() {
            let file = std::fs::read(&restart.snapshot).expect("snapshot written while paused");
            assert!(file.starts_with(b"gg-snapshot "));
            held = Some(restart.snapshot);
            let restarted = gg_api::Restarted {
                snapshot_ms: restart.snapshot_ms,
                teardown_ms: 1,
                apply_ms: 2,
                build_ms: 3,
                restore_ms: 4,
                loaded: Some(0x4000),
            };
            api.restarted(Ok(restarted), stepper.ticks);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let answered = handle.join().expect("client finished");
    if crate::patch::aslr_reference() == 0 {
        // Without an exported `main`, `patch::refusal` rejects with `api.patch`, NOT `api.restart`.
        assert_eq!(answered.expect_err("refused").code, "api.patch");
    } else {
        let patched = answered.expect("restarted while paused");
        assert_eq!(held, Some(path));
        assert!(patched.restarted.is_some());
    }
}

/// Server-side `children` cap truncates child IDs, emits `children_more` only when truncated, and
/// isolates cached `EntitiesCache` payloads across distinct caps.
#[test]
fn entities_and_entity_cap_children_with_cache_isolation() {
    let mut world = crate::World::default();
    let root = world.spawn((Transform::IDENTITY, Name("Root".to_owned())));
    let root_id = world.id(root).expect("alive");
    let mut child_ids = Vec::new();
    for i in 0..5 {
        let child = world.spawn((Transform::IDENTITY, Name(format!("C{i}"))));
        world.set_parent(child, Some(root)).expect("alive");
        child_ids.push(world.id(child).expect("alive").to_string());
    }
    let all = Which {
        with: None,
        from: &Among::All,
        name: None,
    };
    let mut cache = EntitiesCache::default();

    // Cap of 2: returns first 2 children and `children_more: 3`.
    let capped_json = cache
        .list(&world, &all, 0, 100, &[], None, Some(2))
        .expect("capped");
    let capped: EntityList = serde_json::from_str(&capped_json).expect("json");
    let root_capped = capped
        .entities
        .iter()
        .find(|e| e.id == root_id.to_string())
        .expect("root listed");
    assert_eq!(root_capped.children, child_ids[..2]);
    assert_eq!(root_capped.children_more, 3);

    // Distinct cap (`None`, all children) must not hit the cap=2 cache entry.
    let full_json = cache
        .list(&world, &all, 0, 100, &[], None, None)
        .expect("full");
    let full: EntityList = serde_json::from_str(&full_json).expect("json");
    let root_full = full
        .entities
        .iter()
        .find(|e| e.id == root_id.to_string())
        .expect("root listed");
    assert_eq!(root_full.children, child_ids);
    assert_eq!(root_full.children_more, 0);
    assert!(
        !full_json.contains("children_more"),
        "omit children_more when 0: {full_json}"
    );

    // `entity` with `children: Some(0)` returns empty children and `children_more: 5`.
    let meshes = gg_renderer::Meshes::default();
    let one_zero: Value = serde_json::from_str(
        &super::world::entity(&world, &meshes, root_id, Some(0), None).expect("entity"),
    )
    .expect("json");
    assert_eq!(one_zero["children"], json!([]));
    assert_eq!(one_zero["children_more"], json!(5));

    // `entity` with `children: Some(5)` omits `children_more`.
    let one_exact: Value = serde_json::from_str(
        &super::world::entity(&world, &meshes, root_id, Some(5), None).expect("entity"),
    )
    .expect("json");
    assert_eq!(one_exact["children"], json!(child_ids));
    assert!(one_exact.get("children_more").is_none());
}

/// Queues one control request at a time and reads its status after the test runs its frames.
///
/// Wait for the server's wake before serving each request. Send the next only after the frame
/// that answers the last, so the first hold's leftover ticks run before the second starts.
fn controls(app: &str) -> (Api, impl FnMut(&str, Value), impl FnMut() -> Status) {
    let (mut api, session) = started(app);
    let (passed, wakes) = mpsc::channel();
    api.set_waker(Box::new(move || {
        let _ = passed.send(());
    }));
    let (mut stream, mut answers) = said_hello(&session);
    let ask = move |method: &str, params: Value| {
        let request = json!({"id": 2, "method": method, "params": params});
        writeln!(stream, "{request}").expect("written");
        wakes.recv_timeout(DEADLINE).expect("request queued");
    };
    let answer = move || {
        let line = gg_api::read_line(&mut answers).expect("an answer");
        let answer: gg_api::Answer = serde_json::from_str(&line.expect("a line")).expect("JSON");
        assert_eq!(answer.error, None);
        serde_json::from_str(answer.result.expect("result").get()).expect("status")
    };
    (api, ask, answer)
}

#[test]
fn concurrent_paused_holds_share_ticks_and_leave_none_owed() {
    let (mut api, _) = started("Api Concurrent Holds");
    let mut cx = Context::seeded(1);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    stepper.pause();
    let (to, answers) = mpsc::channel();
    for (id, key) in [(1, "KeyW"), (2, "KeyA")] {
        let call = parse(&Request {
            id,
            key: None,
            again: false,
            method: "input".into(),
            params: json!({"events":[{"key":{"key":key,"pressed":true}}], "hold":4}),
        })
        .unwrap();
        api.answer_control(
            &mut cx,
            &mut stack,
            &mut stepper,
            call,
            Arc::new(Grant::all()),
            reply(id, &to),
        );
    }
    api.serve(&mut cx, &mut stack, &mut stepper);
    assert_eq!(stepper.step(Duration::ZERO, |_| true, || Duration::ZERO), 4);
    api.serve(&mut cx, &mut stack, &mut stepper);
    assert_eq!(answers.try_iter().count(), 2);
    assert_eq!(stepper.step(Duration::ZERO, |_| true, || Duration::ZERO), 0);
}

/// `step` and held `input` count ticks run across jumps in either direction.
#[test]
fn step_and_held_input_track_ticks_run_across_jump_to() {
    let (mut api, mut ask, mut answer) = controls("Api JumpTo");
    let mut cx = Context::seeded(11);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    stepper.pause();

    ask("step", json!({"ticks": 4}));
    // Limit each frame to one tick so the jumps fall between steps.
    for tick in 1..=4 {
        api.serve(&mut cx, &mut stack, &mut stepper);
        assert!(!api.steps.is_empty(), "step answered before tick {tick}");
        assert_eq!(stepper.step(Tick::DT, |_| true, || Tick::DT * 2), 1);
        match tick {
            1 => stepper.jump_to(500),
            2 => stepper.jump_to(2),
            _ => {}
        }
    }
    api.serve(&mut cx, &mut stack, &mut stepper);
    assert_eq!(stepper.ran(), 4);
    assert_eq!(stepper.steps(), 0);
    assert_eq!(answer().ticks, 4);

    ask("resume", Value::Null);
    api.serve(&mut cx, &mut stack, &mut stepper);
    assert!(!answer().paused);
    let events = json!([{"key": {"key": "KeyW", "pressed": true}}]);
    for jump in [1000, 5] {
        ask("input", json!({"events": events, "hold": 4}));
        api.serve(&mut cx, &mut stack, &mut stepper);
        assert!(cx.input().key_down(Key::KeyW), "hold before jump to {jump}");
        assert_eq!(stepper.step(Tick::DT * 3, |_| true, || Duration::ZERO), 3);
        stepper.jump_to(jump);

        // The barrier must let just the fourth tick through in the new world.
        api.serve(&mut cx, &mut stack, &mut stepper);
        assert!(cx.input().key_down(Key::KeyW), "hold after jump to {jump}");
        assert_eq!(stepper.step(Tick::DT * 3, |_| true, || Duration::ZERO), 1);
        api.serve(&mut cx, &mut stack, &mut stepper);
        assert_eq!(answer().ticks, jump + 1, "hold across jump to {jump}");
        assert!(!cx.input().key_down(Key::KeyW));
        assert_eq!(stepper.step(Duration::ZERO, |_| true, || Duration::ZERO), 2);
    }
}

/// A jump after `serve` sets the barrier and before `step` runs must neither stall nor overshoot.
///
/// This is where `main_loop::run_frame` runs `net_turn`.
#[test]
fn held_input_barrier_survives_jump_to_between_serve_and_step() {
    let (mut api, mut ask, mut answer) = controls("Api MidFrame JumpTo");
    let mut cx = Context::seeded(13);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    assert_eq!(stepper.step(Tick::DT * 8, |_| true, || Duration::ZERO), 8);
    stepper.jump_to(50);

    let events = json!([{"key": {"key": "KeyW", "pressed": true}}]);
    for jump in [500, 2] {
        ask("input", json!({"events": events, "hold": 3}));
        api.serve(&mut cx, &mut stack, &mut stepper);
        stepper.jump_to(jump);
        assert!(cx.input().key_down(Key::KeyW));
        assert_eq!(stepper.step(Tick::DT * 6, |_| true, || Duration::ZERO), 3);
        api.serve(&mut cx, &mut stack, &mut stepper);
        assert_eq!(answer().ticks, jump + 3, "mid-frame jump to {jump}");
        assert!(!cx.input().key_down(Key::KeyW));
    }
}

/// Held `input` resolves by wall-clock time when the world starts held (paused or unpaused, as
/// behind a pause menu) or becomes held mid-hold, keeping `Api::is_idle` false while pending,
/// leaving `stepper.barrier` unset so `main_loop` ticks nothing, and releasing held keys cleanly.
#[test]
fn held_input_resolves_in_wall_clock_time_when_world_is_frozen() {
    let (mut api, session) = started("Api Frozen Hold");
    let mut cx = Context::seeded(12);
    let mut stack = Stack::default();
    let mut stepper = Stepper::default();
    // Stage 1: starts frozen via `hold_world(true)` while paused.
    cx.hold_world(true);
    stepper.pause();

    let (stage_tx, stage_rx) = mpsc::channel::<u8>();
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let client = thread::spawn(move || {
        let mut client = Client::connect(&session, "test", DEADLINE).expect("connects");
        let events = json!([{"key": {"key": "KeyW", "pressed": true}}]);
        // Stage 1: world_held() + paused.
        let s1: Status = client
            .call_as("input", json!({"events": events, "hold": 2}))
            .expect("held while world_held and paused");
        stage_tx.send(1).expect("stage 1");
        ready_rx.recv().expect("stage 2 ready");

        // Stage 2: world_held() + unpaused (pause menu while running).
        let _: Status = client.call_as("resume", ()).expect("resumed");
        let s2: Status = client
            .call_as("input", json!({"events": events, "hold": 2}))
            .expect("held while world_held and unpaused");
        stage_tx.send(2).expect("stage 2");
        ready_rx.recv().expect("stage 3 ready");

        // Stage 3: starts unfrozen, then freezes via `hold_world(true)` mid-hold.
        let s3: Status = client
            .call_as("input", json!({"events": events, "hold": 4}))
            .expect("held across mid-hold hold_world");
        stage_tx.send(3).expect("stage 3");
        ready_rx.recv().expect("stage 4 ready");

        // Stage 4: unfrozen again — returns to tick-counted holds.
        let s4: Status = client
            .call_as("input", json!({"events": events, "hold": 2}))
            .expect("held after unfreezing");
        (s1, s2, s3, s4)
    });

    let mut stage = 0u8;
    let mut saw_not_idle_while_paused_hold = false;
    let mut saw_unpaused_held_no_barrier = false;
    let mut froze_mid_3 = false;
    let mut ticks_at_freeze_3 = 0u64;
    let mut ticks_after_stage_2 = 0u64;
    let mut ticks_after_stage_3 = 0u64;
    let mut stage_4_w_ticks = 0u64;
    let start = Instant::now();
    while !client.is_finished() {
        assert!(start.elapsed() < DEADLINE, "frozen hold timed out");
        while let Ok(done) = stage_rx.try_recv() {
            stage = done;
            match stage {
                1 => {
                    // Stage 2 keeps `hold_world(true)` while client resumes.
                    ready_tx.send(()).expect("signal stage 2");
                }
                2 => {
                    ticks_after_stage_2 = stepper.ran();
                    // Stage 3 starts unfrozen.
                    cx.hold_world(false);
                    ready_tx.send(()).expect("signal stage 3");
                }
                3 => {
                    ticks_after_stage_3 = stepper.ran();
                    // Stage 4 unfreezes completely again.
                    cx.hold_world(false);
                    ready_tx.send(()).expect("signal stage 4");
                }
                _ => {}
            }
        }
        api.serve(&mut cx, &mut stack, &mut stepper);
        if stage == 0 && !api.holds.is_empty() {
            assert!(
                !api.is_idle(&stepper),
                "wall-clock hold must keep Api::is_idle false while paused"
            );
            assert!(
                matches!(api.holds[0].until, HoldUntil::Time(_)) && stepper.steps() == 0,
                "frozen paused hold must use wall-clock time without queuing steps"
            );
            saw_not_idle_while_paused_hold = true;
        }
        if stage == 1 && !api.holds.is_empty() {
            assert!(
                matches!(api.holds[0].until, HoldUntil::Time(_)),
                "frozen unpaused hold must use wall-clock time"
            );
            saw_unpaused_held_no_barrier = true;
        }
        if stage == 2 && froze_mid_3 && !api.holds.is_empty() {
            assert!(
                matches!(api.holds[0].until, HoldUntil::Time(_)),
                "mid-hold freeze must convert pending hold to wall-clock time"
            );
        }
        // Mirror `main_loop::run_frame`: skip ticks while `world_held` unless paused or a
        // tick-counted hold places a barrier.
        let has_tick_barrier = api
            .holds
            .iter()
            .any(|holding| matches!(holding.until, HoldUntil::Ticks(_)));
        let ran = if !cx.world_held() || stepper.paused() || has_tick_barrier {
            stepper.step(
                Tick::DT,
                |_| {
                    if stage == 3 && cx.input().key_down(Key::KeyW) {
                        stage_4_w_ticks += 1;
                    }
                    true
                },
                || Duration::ZERO,
            )
        } else {
            0
        };
        if stage == 2 && !froze_mid_3 && !api.holds.is_empty() && ran > 0 {
            cx.hold_world(true);
            ticks_at_freeze_3 = stepper.ran();
            froze_mid_3 = true;
        }
        thread::sleep(Duration::from_millis(2));
    }

    let (s1, s2, s3, s4) = client.join().expect("client finished");
    assert!(saw_not_idle_while_paused_hold);
    assert!(saw_unpaused_held_no_barrier);
    assert!(froze_mid_3);
    assert_eq!(s1.ticks, 0, "stage 1 stepped no ticks while world_held");
    assert!(s1.paused && s1.held.is_empty());
    assert_eq!(
        ticks_after_stage_2, 0,
        "stage 2 stepped no ticks while world_held and unpaused"
    );
    assert_eq!(s2.ticks, 0);
    assert!(!s2.paused && s2.held.is_empty());
    assert_eq!(
        ticks_after_stage_3, ticks_at_freeze_3,
        "stage 3 stepped no further ticks after mid-hold freeze"
    );
    assert!(s3.held.is_empty());
    assert_eq!(
        stage_4_w_ticks, 2,
        "stage 4 resumed normal 2-tick hold after unfreezing"
    );
    assert!(s4.ticks >= ticks_after_stage_3 + 2);
    assert!(s4.held.is_empty());
    assert!(!cx.input().key_down(Key::KeyW));
    stepper.pause();
    assert!(api.is_idle(&stepper), "idle again once holds finish");
}

/// A single batch can contain the peak and landing. No remaining tick sees the held press.
#[test]
fn a_sampled_hold_ends_inside_a_batch_and_releases_only_its_press() {
    use crate::{Layer, Ticker, Ticks, World};

    #[derive(Clone, crate::Component)]
    struct Jump {
        height: u64,
        grounded: bool,
    }
    #[derive(Clone, Copy)]
    struct Play(crate::Entity);
    impl Layer for Play {
        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::new(*self))
        }
    }
    impl Ticker for Play {
        fn tick(&mut self, world: &mut World, tick: Tick) {
            let jump = world.get_mut::<Jump>(self.0).expect("alive");
            jump.height = if tick.number == 1 { 4 } else { 0 };
            jump.grounded = tick.number >= 2;
        }
    }

    let request = Request {
        id: 1,
        key: None,
        again: false,
        method: "input".into(),
        params: json!({
            "events": [{"key": {"key": "Space", "pressed": true}}],
            "hold": 8,
            "observe": {
                "entity": "Hero",
                "fields": ["Jump.height", "Jump.grounded"],
                "until": {"rising_edge": "Jump.grounded"}
            }
        }),
    };
    let input = || parse(&request).expect("sampled input");
    let required = needs("input", &input());
    for missing in ["input", "play", "read:Jump", "read:Name"] {
        let grant = Grant::parse(
            ["input", "play", "read:Jump", "read:Name"]
                .into_iter()
                .filter(|s| *s != missing),
        )
        .expect("grant");
        assert_eq!(
            granted(&grant, "input", &required).unwrap_err().code,
            "api.ungranted",
            "{missing}"
        );
    }

    let (mut api, _) = started("Api Observed");
    let (to, answers) = mpsc::channel();
    for worker in [false, true] {
        let mut cx = Context::seeded(1);
        let hero = cx.world_mut().spawn((
            Name("Hero".into()),
            Jump {
                height: 0,
                grounded: true,
            },
        ));
        let mut stack = Stack::default();
        stack.push_layer(Play(hero));
        stack.attach(&mut cx).expect("attached");
        if worker {
            stack.tick_away(true).expect("thread");
        }
        let mut stepper = Stepper::default();
        stepper.pause();
        let other = InputEvent::Key {
            key: "KeyD".into(),
            pressed: true,
            repeat: false,
        };
        hand(&mut cx, &mut stack, &[other], &mut Vec::new(), None).expect("pressed");
        api.answer_control(
            &mut cx,
            &mut stack,
            &mut stepper,
            input(),
            Arc::new(Grant::all()),
            reply(1, &to),
        );
        assert!(cx.raw_input().key_down(Key::Space));
        stepper.step_batch(Duration::ZERO, |first, most, share| {
            stack.run_ticks(&mut cx, first, most, false, share, Instant::now(), 0.0)
        });
        stack.collect(&mut cx, &mut stepper);
        api.serve(&mut cx, &mut stack, &mut stepper);
        let answer: Value = serde_json::from_str(&answers.try_recv().expect("finished").0).unwrap();
        assert_eq!(answer["result"]["reason"], "rising_edge", "{answer}");
        assert_eq!(
            answer["result"]["fields"]["Jump.height"]["max"],
            json!({"value":4, "tick":2, "elapsed":2})
        );
        assert_eq!((stepper.ticks, stepper.steps()), (3, 0));
        assert!(stepper.paused() && cx.raw_input().key_down(Key::KeyD));
        assert!(!cx.raw_input().key_down(Key::Space));

        api.answer_control(
            &mut cx,
            &mut stack,
            &mut stepper,
            input(),
            Arc::new(Grant::all()),
            reply(2, &to),
        );
        cx.dev.revisions += 1;
        api.serve(&mut cx, &mut stack, &mut stepper);
        let answer: Value =
            serde_json::from_str(&answers.try_recv().expect("interrupted").0).unwrap();
        assert_eq!(answer["error"]["code"], "api.observation_changed");
        assert_eq!(stepper.steps(), 0);
        assert!(!cx.raw_input().key_down(Key::Space));
    }
}

#[test]
fn a_revision_guards_both_worlds_and_a_preview_leaves_no_edit() {
    let (mut api, session) = started("Guarded edits");
    let other = session.clone();
    let mut cx = Context::seeded(1);
    let entity = cx
        .world_mut()
        .spawn((Transform::IDENTITY, Name("Hero".into())));
    let id = cx.world().id(entity).expect("alive").to_string();
    let generator = crate::TileGen {
        width: 12,
        height: 8,
        ..crate::TileGen::default()
    };
    let map = (crate::TileMap::default(), generator);
    let map = cx.world_mut().spawn(map);
    let drawn = crate::TileMap {
        tiles: vec!["o".into(), "oo".into()],
        ..crate::TileMap::default()
    };
    let drawn = cx.world_mut().spawn(drawn);
    let grid = cx.world_mut().spawn(crate::Sand {
        width: 4,
        height: 2,
        ..crate::Sand::default()
    });
    let named = |entity| cx.world().id(entity).expect("alive").to_string();
    let [map, drawn, grid] = [map, drawn, grid].map(named);
    let mut stack = Stack::default();
    stack.attach(&mut cx).expect("attached");
    stack.play(&mut cx, 0);
    // The copy's first frame makes its map, and none makes that of the scene as edited.
    cx.draw_world(1.0, 0.0, 0);
    let mut stepper = Stepper::default();
    stepper.pause();
    let client = move |mut editor: Client| {
        let mut agent = Client::connect(&other, "second", DEADLINE).expect("another editor");
        let mut row = json!({"preview":true, "operations":[
            {"set":{"id":map, "component":"TileMap.tiles[1]", "value":"oooo"}}
        ]});
        let preview: Applied = agent.call_as("apply", &row).expect("preview");
        assert!(preview.not_kept.is_none(), "{:?}", preview.not_kept);
        let planned = preview.change.expect("plan");
        assert_eq!(planned.target, gg_api::EditTarget::Both);
        let at = json!({"id":row["operations"][0]["set"]["id"], "component":"TileMap.tiles[1]"});
        let shown: Value = agent.call_as("get", &at).expect("the row");
        let explained: gg_api::Explanation = agent.call_as("explain", &at).expect("explained");
        assert_eq!(explained.authored.as_ref(), Some(&shown));
        row["expect"] = json!({"value":shown});
        let guarded: Applied = agent.call_as("apply", &row).expect("a guarded preview");
        assert!(guarded.not_kept.is_none(), "{:?}", guarded.not_kept);
        let field = json!({"id":id, "component":"Transform.translation.x"});
        let read = |client: &mut Client| {
            let mut request = field.clone();
            request["context"] = json!(true);
            client
                .call_as::<gg_api::Reading>("get", request)
                .expect("context")
        };
        let initial = read(&mut agent);
        let hero: Value = editor
            .call_as("entity", json!({"id":"Hero"}))
            .expect("hero");
        assert_eq!(hero["observation"], json!(initial.observation));
        assert_eq!(initial.id, id);
        let first = initial.observation.revision;
        let mut edit = json!({
            "if_revision":first, "preview":true, "operations":[
                {"set":{"id":"Hero","component":"Transform.translation.x","value":5}},
                {"create":{"components":{"Name":"New"}}}
            ]
        });
        let preview: Applied = agent.call_as("apply", &edit).expect("preview");
        assert!(preview.edit.is_none() && preview.pid.is_none());
        let planned = preview.change.expect("plan");
        assert!(planned.preview && planned.undo.is_none());
        assert_eq!(planned.revision, first);
        assert_eq!(planned.target, gg_api::EditTarget::Both);
        assert_eq!(planned.targets, [id.clone(), preview.entities[0].clone()]);
        assert_eq!(planned.fields[0].id, id);
        assert_eq!(planned.fields[0].path, "translation.x");
        assert_eq!(read(&mut editor).observation.revision, first);
        let empty: History = editor.call_as("edits", ()).expect("history");
        assert!(empty.authors.is_empty());
        edit["preview"] = json!(false);
        let applied: Applied = editor.call_as("apply", &edit).expect("commit");
        assert_eq!(applied.entities, preview.entities, "preview consumed no ID");
        let receipt = applied.change.expect("commit");
        assert_eq!(receipt.targets, planned.targets);
        assert_eq!(receipt.fields, planned.fields);
        assert_eq!(receipt.undo, Some(1));
        assert_eq!(receipt.before, first);
        assert_ne!(receipt.revision, first);
        assert_eq!(
            agent.call("apply", edit.clone()).expect_err("stale").code,
            "api.stale_revision"
        );
        let current = read(&mut agent);
        assert_eq!(current.observation.revision, receipt.revision);
        assert!(current.observation.authored > initial.observation.authored);
        let x: f64 = agent.call_as("get", &field).expect("a legacy scalar");
        assert_eq!(x, 5.0);
        row["preview"] = json!(false);
        let applied: Applied = agent.call_as("apply", &row).expect("commit");
        assert!(applied.not_kept.is_none(), "as its preview said");
        for (id, component, value) in [
            (&drawn, "TileMap.tiles[1]", json!("oooo")),
            (&grid, "Sand.seed", json!(5)),
        ] {
            let shown = json!({"id":id, "component":component});
            let shown: Value = agent.call_as("get", shown).expect("read");
            let set = json!({"id":id, "component":component, "value":value});
            let set = json!({"operations":[{"set":set}], "expect":{"value":shown}});
            let applied: Applied = agent.call_as("apply", set).expect("commit");
            assert!(applied.not_kept.is_none(), "{:?}", applied.not_kept);
        }
        let stopped: Status = agent.call_as("stop", ()).expect("stopped");
        let stopped = stopped.observation.expect("context");
        assert_eq!(
            stopped.scene_generation,
            initial.observation.scene_generation
        );
        assert_ne!(stopped.generation, initial.observation.generation);
        assert_eq!(read(&mut editor).value, json!(x));
        edit["if_revision"] = json!(receipt.revision);
        assert_eq!(
            agent.call("apply", edit).expect_err("world changed").code,
            "api.stale_revision"
        );
    };
    serving(
        &mut api,
        &mut cx,
        &mut stack,
        &mut stepper,
        session,
        client,
        |_, _, _| {},
    );
}
