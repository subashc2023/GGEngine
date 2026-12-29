use gg_core::math::{DVec3, Quat};
use gg_renderer::{Mipmaps, Texture, Textures};

use super::*;
use crate::WorldInternal;
use crate::ecs::Log;
use crate::ecs::hierarchy::tests::check_links;
use crate::ecs::id::check_ids;
use crate::ecs::scene::tests::unchanged;
use crate::reflect::fixtures::{Everything, Handle, everything, same_snapshots, snapshot};
use crate::{Name, Reflect, Transform};
use gg_renderer::Sprite;

/// A component opaque as a whole, like [`MeshDraw`](gg_renderer::MeshDraw).
///
/// A world keeps one, but no value makes one.
#[derive(Clone, Debug, PartialEq, crate::Component)]
#[reflect(opaque)]
pub(in super::super) struct Sealed(pub(in super::super) u32);

/// A seeded world's entities, the same each time:
///
/// - `r`, a root, with children `a` then `s`.
/// - `a`, with a sprite of its own texture and children `b`, `c`, `d`.
/// - `e`, `b`'s child.
/// - `f`, a root whose `Everything` targets `e` and keeps `Handle(99)`.
/// - `g`, a root with only `Sealed`.
pub(in super::super) struct Fixture {
    pub(in super::super) world: World,
    pub(in super::super) r: Entity,
    pub(in super::super) a: Entity,
    pub(in super::super) s: Entity,
    pub(in super::super) b: Entity,
    pub(in super::super) c: Entity,
    pub(in super::super) d: Entity,
    pub(in super::super) e: Entity,
    pub(in super::super) f: Entity,
    pub(in super::super) g: Entity,
    pub(in super::super) texture: Texture,
    /// Each entity's ID, which a dead entity's handle no longer gives.
    ids: Vec<(Entity, EntityId)>,
}

impl Fixture {
    pub(in super::super) fn id(&self, entity: Entity) -> EntityId {
        let found = self.ids.iter().find(|&&(other, _)| other == entity);
        found.expect("one of the fixture's").1
    }
}

pub(in super::super) fn fixture() -> Fixture {
    let mut world = World::seeded(0x0905);
    let registered = [
        world.register::<Transform>(),
        world.register::<Sprite>(),
        world.register::<Everything>(),
        world.register::<Sealed>(),
    ];
    registered
        .into_iter()
        .for_each(|done| done.expect("registered"));
    let texture = Textures::default().add("own", [1, 1], &[255, 0, 0, 255], Mipmaps::None);
    let texture = texture.expect("a texture");
    world
        .assets_mut()
        .add_texture(texture, "own.png".into(), "own.png".into());
    let at = |x: f32| Transform {
        translation: DVec3::new(f64::from(x), 0.0, 0.0),
        ..Transform::IDENTITY
    };
    let r = world.spawn(at(0.0));
    let sprite = Sprite {
        texture: Some(texture),
        ..Sprite::default()
    };
    let a = world.spawn((at(1.0), sprite));
    let s = world.spawn(at(2.0));
    let [b, c, d, e] = [3.0, 4.0, 5.0, 6.0].map(|x| world.spawn(at(x)));
    for (child, parent) in [(a, r), (s, r), (b, a), (c, a), (d, a), (e, b)] {
        world.set_parent(child, Some(parent)).expect("no cycle");
    }
    let f = world.spawn(Everything {
        target: Some(e),
        handle: Handle(99),
        ..everything()
    });
    let g = world.spawn(Sealed(5));
    let ids = [r, a, s, b, c, d, e, f, g].map(|entity| (entity, world.id(entity).expect("alive")));
    Fixture {
        world,
        r,
        a,
        s,
        b,
        c,
        d,
        e,
        f,
        g,
        texture,
        ids: ids.to_vec(),
    }
}

/// Every component of every entity, by entity then component, in any table.
pub(in super::super) fn sorted(world: &World) -> Vec<(Entity, EntityId, String, Value)> {
    let mut all = snapshot(world);
    all.sort_by(|a, b| (a.0, &a.2).cmp(&(b.0, &b.2)));
    all
}

fn children(world: &World, entity: Entity) -> Vec<Entity> {
    world.children(entity).expect("alive").collect()
}

fn named(name: &'static str, value: Value) -> (Ident, Value) {
    (name.into(), value)
}

/// Applies `operation`, undoes, redoes and undoes it, and returns what redoes it.
///
/// It checks the world against its state before and after, by handle.
fn round_trip(world: &mut World, mut operation: Operation) -> Inverse {
    let said = operation.to_string();
    let before = sorted(world);
    let inverse = world.apply(&mut operation);
    let mut inverse = inverse.unwrap_or_else(|error| panic!("{error}"));
    let after = sorted(world);
    for (step, expected) in [
        ("undone", &before),
        ("redone", &after),
        ("undone again", &before),
    ] {
        let stepped = world.undo(&mut inverse);
        stepped.unwrap_or_else(|error| panic!("{said} {step}: {error}"));
        assert!(same_snapshots(&sorted(world), expected), "{said} {step}");
        check_ids(world);
        check_links(world);
    }
    inverse
}

#[test]
fn each_operation_is_undone_and_redone_exactly() {
    let mut x = fixture();
    let [a, b, e, f, g] = [x.a, x.b, x.e, x.f, x.g].map(|entity| x.id(entity));
    let target = |entity| Value::Option(Some(Box::new(Value::Entity(entity))));
    let held = Everything {
        target: Some(x.c),
        count: 1,
        ..everything()
    };
    let held = held.to_value();
    for operation in [
        Operation::Create {
            entity: None,
            parent: Some(b),
            components: vec![
                named("Transform", Transform::IDENTITY.to_value()),
                named("Sprite", Sprite::default().to_value()),
                named("Everything", held.clone()),
            ],
        },
        Operation::Delete { entity: a },
        Operation::Duplicate {
            entity: a,
            copies: Vec::new(),
        },
        Operation::Add {
            entity: g,
            component: "Transform".into(),
            value: Transform::IDENTITY.to_value(),
        },
        Operation::Remove {
            entity: a,
            component: "Sprite".into(),
        },
        Operation::Set {
            entity: f,
            component: "Everything".into(),
            path: "target".to_owned(),
            value: target(x.c),
        },
        Operation::Set {
            entity: f,
            component: "Everything".into(),
            path: String::new(),
            value: held,
        },
        Operation::Reparent {
            entity: e,
            parent: Some(f),
        },
        Operation::Reparent {
            entity: a,
            parent: None,
        },
    ] {
        let redo = round_trip(&mut x.world, operation);
        x.world.release(redo);
    }
    // Opaque state, which no value reads, came back too.
    let sprite = x.world.get::<Sprite>(x.a).expect("a sprite");
    assert_eq!(sprite.texture, Some(x.texture));
    let all = x.world.get::<Everything>(x.f).expect("everything");
    assert_eq!(all.handle, Handle(99));
    assert_eq!(x.world.get::<Sealed>(x.g), Some(&Sealed(5)));
}

/// A duplicate copies an entity and its descendants, opaque state included, each under a new
/// ID.
///
/// - The entity's copy is its parent's last child. Other copies sit under their parent's copy,
///   in the originals' order.
/// - A reference to a copied entity points at its copy. A reference to an entity outside stays.
/// - Undo is refused, changing nothing, once a copy has a foreign child or is gone.
#[test]
fn a_duplicate_copies_a_subtree_typed_under_ids_of_its_own() {
    let mut x = fixture();
    x.world.set_parent(x.f, Some(x.a)).expect("no cycle");
    x.world.set_parent(x.g, Some(x.f)).expect("no cycle");
    let mut duplicate = Operation::Duplicate {
        entity: x.id(x.a),
        copies: Vec::new(),
    };
    let mut inverse = x.world.apply(&mut duplicate).expect("applied");
    let Operation::Duplicate { copies, .. } = &duplicate else {
        unreachable!("applied as it was")
    };
    let copied = copies.iter().map(|&id| x.world.entity(id).expect("alive"));
    let copied: Vec<Entity> = copied.collect();
    // Each parent before its children.
    let [a, b, c, d, f, e, g] = copied[..] else {
        panic!("seven copies: {copies:?}");
    };
    assert_eq!(children(&x.world, x.r), [x.a, x.s, a]);
    assert_eq!(children(&x.world, a), [b, c, d, f]);
    assert_eq!(children(&x.world, b), [e]);
    assert_eq!(children(&x.world, f), [g]);
    for (copy, original) in [(a, x.a), (b, x.b), (c, x.c), (d, x.d), (e, x.e), (f, x.f)] {
        let at = x.world.get::<Transform>(copy);
        assert_eq!(at, x.world.get::<Transform>(original));
        assert_ne!(x.world.id(copy), Some(x.id(original)));
    }
    let sprite = x.world.get::<Sprite>(a).expect("copied");
    assert_eq!(sprite.texture, Some(x.texture), "opaque");
    assert_eq!(x.world.get::<Sealed>(g), Some(&Sealed(5)));
    let all = x.world.get::<Everything>(f).expect("copied");
    assert_eq!(all.target, Some(e), "its copy's");
    assert_eq!(all.handle, Handle(99));
    let all = x.world.get::<Everything>(x.f).expect("kept");
    assert_eq!(all.target, Some(x.e));
    check_ids(&x.world);
    check_links(&x.world);
    let mut again = Operation::Duplicate {
        entity: x.id(x.f),
        copies: Vec::new(),
    };
    let redo = x.world.apply(&mut again).expect("applied");
    let again = x.world.entity(again.entity().expect("written in"));
    let all = x.world.get::<Everything>(again.expect("alive"));
    assert_eq!(all.expect("copied").target, Some(x.e));
    x.world.release(redo);
    let extra = x.world.spawn(Transform::IDENTITY);
    x.world.set_parent(extra, Some(c)).expect("no cycle");
    for (code, case) in [
        ("ecs.has_children", "a child it didn't make"),
        ("ecs.no_entity", "a copy gone"),
    ] {
        if code == "ecs.no_entity" {
            x.world.despawn(extra).expect("alive");
            x.world.despawn(d).expect("alive");
        }
        let before = sorted(&x.world);
        let refused = x.world.undo(&mut inverse).expect_err(case);
        assert_eq!(refused.code(), code, "{refused}");
        assert!(same_snapshots(&sorted(&x.world), &before), "{case}");
    }
}

/// Refers to entities each way a value can, and holds what a set refuses.
///
/// What a set refuses is a count above its max, and a non-unit rotation in a variant with an
/// entity.
#[derive(Clone, Debug, PartialEq, crate::Component)]
struct Links {
    to: Option<Entity>,
    all: Vec<Entity>,
    tie: Tie,
    #[reflect(max = 9)]
    count: u8,
}

#[derive(Clone, Debug, PartialEq, crate::Reflect)]
enum Tie {
    Turned { to: Entity, turn: Quat },
}

/// A duplicate points copies' references to originals at the copies, wherever held.
///
/// It doesn't set the components again, so the rest is copied bit for bit, even what a set would
/// refuse.
#[test]
fn a_duplicate_points_references_at_the_copies_keeping_what_a_set_refuses() {
    let mut x = fixture();
    let drifted = Quat::from_xyzw(-0.0, 0.0, 0.6, 0.9);
    let links = Links {
        to: Some(x.e),
        all: vec![x.c, x.r],
        tie: Tie::Turned {
            to: x.d,
            turn: drifted,
        },
        count: 200,
    };
    x.world.insert(x.b, links.clone()).expect("alive");
    let mut duplicate = Operation::Duplicate {
        entity: x.id(x.a),
        copies: Vec::new(),
    };
    x.world.apply(&mut duplicate).expect("applied");
    let Operation::Duplicate { copies, .. } = &duplicate else {
        unreachable!("applied as it was")
    };
    let copied = copies.iter().map(|&id| x.world.entity(id).expect("alive"));
    let [_, b, c, d, e] = copied.collect::<Vec<Entity>>()[..] else {
        panic!("five copies: {copies:?}");
    };
    let copy = x.world.get::<Links>(b).expect("copied");
    let expected = Links {
        to: Some(e),
        all: vec![c, x.r],
        tie: Tie::Turned {
            to: d,
            turn: drifted,
        },
        count: 200,
    };
    assert_eq!(copy, &expected, "the outside one kept");
    let bits = |turn: Quat| turn.to_array().map(f32::to_bits);
    let Tie::Turned { turn, .. } = copy.tie;
    assert_eq!(bits(turn), bits(drifted));
    let original = x.world.get::<Links>(x.b);
    assert_eq!(original, Some(&links), "the original's kept");
    check_ids(&x.world);
    check_links(&x.world);
}

/// A duplicate's copies of an exclusive field are false, so it stays true only on the original.
#[test]
fn a_duplicates_exclusive_fields_are_false() {
    let (mut world, [lit, ..], _) = lamps();
    let mut duplicate = Operation::Duplicate {
        entity: world.id(lit).expect("alive"),
        copies: Vec::new(),
    };
    world.apply(&mut duplicate).expect("applied");
    let copy = world.entity(duplicate.entity().expect("written in"));
    let copy = world.get::<Lamp>(copy.expect("alive")).expect("copied");
    assert_eq!(
        copy,
        &Lamp {
            lit: false,
            watts: 40
        }
    );
    assert!(world.get::<Lamp>(lit).expect("kept").lit);
}

#[test]
fn a_delete_undone_gives_back_each_entity_under_its_handle() {
    let mut x = fixture();
    let taken = [x.e, x.b, x.c, x.d, x.a];
    let mut delete = Operation::Delete { entity: x.id(x.a) };
    let mut inverse = x.world.apply(&mut delete).expect("deleted");
    assert_eq!(inverse.kept(), taken.len());
    for gone in taken {
        assert!(!x.world.contains(gone), "{gone}");
        assert_eq!(x.world.entity(x.id(gone)), None, "{gone}");
    }
    assert_eq!(children(&x.world, x.r), [x.s]);
    // A reference into it dangles, like after a despawn, so the world saves it as none.
    let roots = [x.r, x.f, x.g];
    let saved = x.world.save_scene(&roots).expect("saved");
    assert!(saved.contains("target: None,"), "{saved}");
    // Its slots are kept, so entities spawned meanwhile don't reuse them.
    let spawned: Vec<Entity> = (0..taken.len()).map(|_| x.world.spawn(())).collect();
    let elsewhere = |new: &Entity| taken.iter().all(|gone| gone.index != new.index);
    assert!(spawned.iter().all(elsewhere), "{spawned:?}");
    for new in spawned {
        x.world.despawn(new).expect("alive");
    }
    x.world.undo(&mut inverse).expect("undone");
    for gone in taken {
        assert_eq!(x.world.entity(x.id(gone)), Some(gone), "{gone}");
    }
    assert_eq!(children(&x.world, x.r), [x.s, x.a], "the root last");
    assert_eq!(children(&x.world, x.a), [x.b, x.c, x.d]);
    assert_eq!(children(&x.world, x.b), [x.e]);
    let all = x.world.get::<Everything>(x.f).expect("everything");
    assert_eq!(all.target, Some(x.e));
    x.world.save_scene(&roots).expect("whole again");
    let sprite = x.world.get::<Sprite>(x.a).expect("a sprite");
    assert_eq!(sprite.texture, Some(x.texture));
    check_ids(&x.world);
    check_links(&x.world);
    // Once redone and dropped, it's gone for good, and its slots are free at the next generation.
    x.world.undo(&mut inverse).expect("redone");
    x.world.release(inverse);
    let spawned: Vec<Entity> = (0..taken.len()).map(|_| x.world.spawn(())).collect();
    for gone in taken {
        assert!(!x.world.contains(gone), "{gone}");
        let generation = gone.generation.checked_add(1).expect("a generation to go");
        let next = Entity {
            index: gone.index,
            generation,
        };
        assert!(spawned.contains(&next), "{gone}'s slot: {spawned:?}");
    }
    check_ids(&x.world);
}

#[test]
fn an_add_builds_on_the_types_base() {
    let mut x = fixture();
    let mut add = Operation::Add {
        entity: x.id(x.s),
        component: "Sprite".into(),
        value: Sprite::default().to_value(),
    };
    x.world.apply(&mut add).expect("added");
    let sprite = x.world.get::<Sprite>(x.s).expect("a sprite");
    assert_eq!(
        sprite.texture,
        Sprite::default().texture,
        "a scene's sprite's"
    );
}

#[test]
fn a_refusal_changes_nothing() {
    let x = fixture();
    let [r, a, s, b, e, f] = [x.r, x.a, x.s, x.b, x.e, x.f].map(|entity| x.id(entity));
    let unknown = fresh();
    let transform = || named("Transform", Transform::IDENTITY.to_value());
    let create = |components| Operation::Create {
        entity: None,
        parent: None,
        components,
    };
    let too_many = Everything {
        count: 200,
        ..everything()
    };
    let set = |entity, path: &str, value| Operation::Set {
        entity,
        component: "Everything".into(),
        path: path.to_owned(),
        value,
    };
    let cases = [
        (Operation::Delete { entity: unknown }, "ecs.no_entity"),
        (
            Operation::Create {
                entity: Some(a),
                parent: None,
                components: Vec::new(),
            },
            "ecs.id_taken",
        ),
        (
            Operation::Create {
                entity: None,
                parent: Some(unknown),
                components: vec![transform()],
            },
            "ecs.no_entity",
        ),
        (
            create(vec![
                transform(),
                named("Velocity", Value::Struct(Vec::new())),
            ]),
            "reflect.unknown_type",
        ),
        (
            create(vec![transform(), named("Parent", Parent(x.r).to_value())]),
            "reflect.read_only",
        ),
        (
            create(vec![transform(), transform()]),
            "reflect.duplicate_component",
        ),
        (
            create(vec![transform(), named("Everything", too_many.to_value())]),
            "reflect.out_of_range",
        ),
        (
            create(vec![transform(), named("Sealed", Value::Opaque)]),
            "reflect.opaque",
        ),
        (
            Operation::Add {
                entity: a,
                component: "Transform".into(),
                value: transform().1,
            },
            "reflect.has_component",
        ),
        (
            Operation::Add {
                entity: s,
                component: "Sealed".into(),
                value: Value::Opaque,
            },
            "reflect.opaque",
        ),
        (
            Operation::Remove {
                entity: s,
                component: "Sprite".into(),
            },
            "reflect.missing_component",
        ),
        (
            Operation::Remove {
                entity: b,
                component: "Parent".into(),
            },
            "reflect.read_only",
        ),
        (set(f, "count", Value::UInt(200)), "reflect.out_of_range"),
        (set(unknown, "count", Value::UInt(1)), "ecs.no_entity"),
        (
            Operation::Reparent {
                entity: r,
                parent: Some(e),
            },
            "ecs.parent_cycle",
        ),
        (
            Operation::Reparent {
                entity: e,
                parent: Some(unknown),
            },
            "ecs.no_entity",
        ),
        (
            Operation::Duplicate {
                entity: unknown,
                copies: Vec::new(),
            },
            "ecs.no_entity",
        ),
        // `a`'s subtree is five.
        (
            Operation::Duplicate {
                entity: a,
                copies: vec![fresh()],
            },
            "ops.bad_copies",
        ),
        (
            Operation::Duplicate {
                entity: s,
                copies: vec![e],
            },
            "ecs.id_taken",
        ),
    ];
    for (mut operation, code) in cases {
        let (mut world, mut twin) = (fixture().world, fixture().world);
        let said = operation.to_string();
        let refused = world.apply(&mut operation).map(|_| ());
        let error = refused.expect_err(&said);
        assert_eq!(error.code(), code, "{said}: {error}");
        assert_eq!(operation.to_string(), said, "an ID written in");
        unchanged(&mut world, &mut twin, &said);
    }
    let mut unknown = create(vec![
        transform(),
        named("Velocity", Value::Struct(Vec::new())),
    ]);
    let error = fixture().world.apply(&mut unknown).map(|_| ());
    let error = error.expect_err("an unknown type");
    let says = "can't create an entity: there's no component type `Velocity`";
    assert!(error.to_string().starts_with(says), "{error}");
    let mut opaque = create(vec![named("Sealed", Value::Opaque)]);
    let error = fixture().world.apply(&mut opaque).map(|_| ());
    let error = error.expect_err("an opaque type");
    let says = "can't create an entity: at `Sealed`: ";
    assert!(error.to_string().starts_with(says), "{error}");
}

/// A set of the field at `path` of `f`'s `Everything`.
fn set(x: &Fixture, path: &str, value: Value) -> Operation {
    Operation::Set {
        entity: x.id(x.f),
        component: "Everything".into(),
        path: path.to_owned(),
        value,
    }
}

/// An ID no entity of the fixture's has.
fn fresh() -> EntityId {
    "0123456789abcdef".parse().expect("an ID")
}

#[test]
fn an_undo_the_world_has_moved_past_is_refused_whole() {
    // Each case is an operation, a change code makes after it, and the code refusing its undo.
    type Case = (
        &'static str,
        fn(&Fixture) -> Operation,
        fn(&mut Fixture),
        &'static str,
    );
    let cases: [Case; 7] = [
        (
            "a set, then a despawn",
            |x| set(x, "count", Value::UInt(1)),
            |x| x.world.despawn(x.f).expect("alive"),
            "ecs.no_entity",
        ),
        (
            "a create, then a child given to what it made",
            |_| Operation::Create {
                entity: Some(fresh()),
                parent: None,
                components: Vec::new(),
            },
            |x| {
                let made = x.world.entity(fresh()).expect("created");
                x.world.set_parent(x.g, Some(made)).expect("no cycle");
            },
            "ecs.has_children",
        ),
        (
            "a remove, then an insert",
            |x| Operation::Remove {
                entity: x.id(x.a),
                component: "Sprite".into(),
            },
            |x| x.world.insert(x.a, Sprite::default()).expect("alive"),
            "reflect.has_component",
        ),
        (
            "a delete, then a load of a descendant's ID",
            |x| Operation::Delete { entity: x.id(x.a) },
            |x| {
                let id = x.id(x.e);
                let text = format!("(\n    entities: {{\n        \"{id}\": (),\n    }},\n)\n");
                x.world.load_scene(&text).expect("loaded");
            },
            "ecs.id_taken",
        ),
        (
            "a delete, then a despawn of its parent",
            |x| Operation::Delete { entity: x.id(x.c) },
            |x| x.world.despawn(x.a).expect("alive"),
            "ecs.no_entity",
        ),
        (
            "a reparent, then one its undo would cycle",
            |x| Operation::Reparent {
                entity: x.id(x.e),
                parent: Some(x.id(x.f)),
            },
            |x| {
                x.world.set_parent(x.b, Some(x.e)).expect("no cycle");
            },
            "ecs.parent_cycle",
        ),
        (
            "a set of a list's element, then the list shortened",
            |x| set(x, "list[1]", Value::UInt(10)),
            |x| {
                let all = x.world.get_mut::<Everything>(x.f).expect("everything");
                all.list.truncate(1);
            },
            "reflect.no_field",
        ),
    ];
    for (case, operation, change, code) in cases {
        let mut x = fixture();
        let mut operation = operation(&x);
        let inverse = x.world.apply(&mut operation);
        let mut inverse = inverse.unwrap_or_else(|error| panic!("{case}: {error}"));
        change(&mut x);
        let (before, version) = (sorted(&x.world), x.world.version());
        // Tried twice, because a refusal leaves the inverse as it was.
        for _ in 0..2 {
            let error = x.world.undo(&mut inverse).expect_err(case);
            assert_eq!(error.code(), code, "{case}: {error}");
            assert!(same_snapshots(&sorted(&x.world), &before), "{case}");
            assert_eq!(x.world.version(), version, "{case}");
        }
        x.world.release(inverse);
    }
}

#[test]
fn an_inverse_is_its_worlds_own() {
    let mut x = fixture();
    let mut delete = Operation::Delete { entity: x.id(x.a) };
    let mut inverse = x.world.apply(&mut delete).expect("deleted");
    let mut other = fixture();
    let before = sorted(&other.world);
    let error = other.world.undo(&mut inverse).expect_err("another world's");
    assert_eq!(error.code(), "ops.other_world", "{error}");
    // Dropped there, it frees none of that world's slots.
    other.world.release(inverse);
    assert!(same_snapshots(&sorted(&other.world), &before));
    let next = other.world.spawn(());
    assert!(
        other
            .ids
            .iter()
            .all(|(entity, _)| entity.index != next.index)
    );
    check_ids(&other.world);
}

/// A lamp: operations keep at most one lit.
#[derive(Clone, Debug, PartialEq, crate::Reflect)]
pub(in super::super) struct Lamp {
    lit: bool,
    watts: u32,
}

impl crate::Component for Lamp {
    fn exclusive() -> Option<&'static str> {
        Some("lit")
    }
}

impl crate::ecs::Writable for Lamp {}

/// A lamp of 40 watts.
pub(in super::super) fn lamp(lit: bool) -> Lamp {
    Lamp { lit, watts: 40 }
}

/// Three lamps, the first two lit by code, and an entity without one.
pub(in super::super) fn lamps() -> (World, [Entity; 3], Entity) {
    let mut world = World::seeded(0x1a3b);
    let lamps = [true, true, false].map(|lit| world.spawn(lamp(lit)));
    let bare = world.spawn(());
    (world, lamps, bare)
}

/// Whether each of `lamps` is lit.
pub(in super::super) fn lit(world: &World, lamps: [Entity; 3]) -> [bool; 3] {
    lamps.map(|lamp| world.get::<Lamp>(lamp).expect("a lamp").lit)
}

/// A create, add or set that lights a lamp puts every other out, and undoes and redoes as one
/// operation. One that puts a lamp out, or sets another field, puts none out.
#[test]
fn an_operation_that_makes_an_exclusive_field_true_makes_it_false_on_every_other_entity() {
    let (mut world, lamps, bare) = lamps();
    let [a, _, c] = lamps.map(|lamp| world.id(lamp).expect("alive"));
    let bare = world.id(bare).expect("alive");
    let lamp = Lamp {
        lit: true,
        watts: 75,
    };
    let set = |entity, path: &str, value| Operation::Set {
        entity,
        component: "Lamp".into(),
        path: path.to_owned(),
        value,
    };
    for (operation, after) in [
        (set(c, "lit", Value::Bool(true)), [false, false, true]),
        (set(c, "", lamp.to_value()), [false, false, true]),
        (set(a, "lit", Value::Bool(true)), [true, false, false]),
        (
            Operation::Create {
                entity: None,
                parent: None,
                components: vec![named("Lamp", lamp.to_value())],
            },
            [false, false, false],
        ),
        (
            Operation::Add {
                entity: bare,
                component: "Lamp".into(),
                value: lamp.to_value(),
            },
            [false, false, false],
        ),
        (set(a, "lit", Value::Bool(false)), [false, true, false]),
        (set(c, "watts", Value::UInt(60)), [true, true, false]),
    ] {
        let said = operation.to_string();
        let mut redo = round_trip(&mut world, operation);
        assert_eq!(lit(&world, lamps), [true, true, false], "{said}");
        world.undo(&mut redo).expect("redone");
        assert_eq!(lit(&world, lamps), after, "{said}");
        world.undo(&mut redo).expect("undone");
        world.release(redo);
    }
}

/// An undo or redo that lights a lamp again puts out each lamp lit since, by another author or
/// code.
///
/// Its own undo lights them again. Those lit when its operation applied stay lit, as the test
/// above shows.
#[test]
fn an_undo_that_makes_an_exclusive_field_true_again_makes_it_false_on_those_made_true_since() {
    let (mut world, [a, b, c], _) = lamps();
    let light = |world: &mut World, lamp, lit| {
        let set = world.set_field(lamp, "Lamp", "lit", &Value::Bool(lit));
        set.expect("a lamp");
    };
    let lit_of = |world: &World, lamps: &[Entity]| -> Vec<bool> {
        let lit = lamps
            .iter()
            .map(|&lamp| world.get::<Lamp>(lamp).map(|lamp| lamp.lit));
        lit.map(|lit| lit.expect("a lamp")).collect()
    };
    light(&mut world, b, false);
    // A delete takes lit a, then code lights c. Undoing the delete puts c out, and back.
    let mut delete = Operation::Delete {
        entity: world.id(a).expect("alive"),
    };
    let mut inverse = world.apply(&mut delete).expect("deleted");
    light(&mut world, c, true);
    world.undo(&mut inverse).expect("undone");
    assert_eq!(lit_of(&world, &[a, b, c]), [true, false, false]);
    world.undo(&mut inverse).expect("redone");
    assert_eq!(lit_of(&world, &[b, c]), [false, true]);
    world.undo(&mut inverse).expect("undone again");
    assert_eq!(lit_of(&world, &[a, b, c]), [true, false, false]);
    world.release(inverse);

    // Lighting c puts a out. Once it's undone, code lights b. Redoing it puts b out too, and back.
    let mut set = Operation::Set {
        entity: world.id(c).expect("alive"),
        component: "Lamp".into(),
        path: "lit".to_owned(),
        value: Value::Bool(true),
    };
    let mut inverse = world.apply(&mut set).expect("set");
    assert_eq!(lit_of(&world, &[a, b, c]), [false, false, true]);
    world.undo(&mut inverse).expect("undone");
    assert_eq!(lit_of(&world, &[a, b, c]), [true, false, false]);
    light(&mut world, b, true);
    world.undo(&mut inverse).expect("redone");
    assert_eq!(lit_of(&world, &[a, b, c]), [false, false, true]);
    world.undo(&mut inverse).expect("undone again");
    assert_eq!(lit_of(&world, &[a, b, c]), [true, true, false]);
    world.release(inverse);
    check_ids(&world);
}

/// A scene or prefab that code loads holding a lit lamp puts out the world's other lamps.
///
/// Lamps lit together in one load stay lit. A load holding no lit lamp puts none out. A create of
/// an instance whose prefab gives a lit lamp puts the others out as one edit.
#[test]
fn a_load_holding_an_exclusive_field_true_makes_it_false_on_the_worlds_others() {
    let scene = |lits: &[bool]| {
        let entities = lits.iter().enumerate().map(|(at, lit)| {
            format!("        \"00000000000000e{at}\": (Lamp: (lit: {lit}, watts: 60)),\n")
        });
        format!(
            "(\n    entities: {{\n{}    }},\n)\n",
            String::from_iter(entities)
        )
    };
    let lit_of = |world: &World, lamp| world.get::<Lamp>(lamp).expect("a lamp").lit;
    for (lits, after) in [
        (&[true][..], [false, false, false]),
        (&[true, true], [false, false, false]),
        (&[false], [true, true, false]),
    ] {
        let (mut world, by_code, _) = lamps();
        let loaded = world.load_scene(&scene(lits)).expect("loaded");
        assert_eq!(lit(&world, by_code), after, "{lits:?} loaded");
        let loaded: Vec<bool> = loaded.iter().map(|&lamp| lit_of(&world, lamp)).collect();
        assert_eq!(loaded, lits, "{lits:?} loaded");
        if let [one] = lits {
            let (mut world, by_code, _) = lamps();
            let placed = world.place_prefab(&scene(lits), None).expect("placed");
            assert_eq!(lit(&world, by_code), after, "{lits:?} placed");
            assert_eq!(lit_of(&world, placed), *one, "{lits:?} placed");
        }
    }

    // A stand whose child is a lit lamp.
    const STAND: &str = r#"(
    entities: {
        "00000000000000f1": (Name: ("stand")),
        "00000000000000f2": (Lamp: (lit: true, watts: 60), Parent: ("00000000000000f1")),
    },
)
"#;
    let mut world = World::seeded(1);
    world.register::<crate::Name>().expect("described");
    let world = &mut world;
    let lamps = [true, true].map(|lit| world.spawn(Lamp { lit, watts: 40 }));
    let path = || "stand.prefab".into();
    let stand = (world.assets_mut()).add_prefab(path(), path(), Some(STAND.into()));
    let root = stand.spawn(world, Transform::IDENTITY).expect("spawned");
    let bulb = children(world, root)[0];
    assert_eq!(lamps.map(|lamp| lit_of(world, lamp)), [false, false]);
    assert!(lit_of(world, bulb));
    for lamp in lamps {
        let set = world.set_field(lamp, "Lamp", "lit", &Value::Bool(true));
        set.expect("a lamp");
    }
    let create = Operation::Create {
        entity: None,
        parent: None,
        components: vec![named("PrefabRoot", PrefabRoot(stand).to_value())],
    };
    let mut redo = round_trip(world, create);
    let all = [lamps[0], lamps[1], bulb];
    assert_eq!(all.map(|lamp| lit_of(world, lamp)), [true, true, true]);
    world.undo(&mut redo).expect("redone");
    assert_eq!(all.map(|lamp| lit_of(world, lamp)), [false, false, false]);
    let lit_now = world.query::<&Lamp>().filter(|lamp| lamp.lit).count();
    assert_eq!(lit_now, 1, "the new instance's lamp alone");
    world.undo(&mut redo).expect("undone");
    world.release(redo);
}

/// A step that takes out a lamp it would light or put out goes through, and its reverse gives the
/// world back. The lamp goes with what it's under, as code moved it there or a prefab gives it.
#[test]
fn a_step_that_takes_out_a_lamp_it_would_set_goes_through_and_back() {
    let steps = |world: &mut World, inverse: &mut Inverse, case: &str| {
        let before = sorted(world);
        world
            .undo(inverse)
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        let stepped = sorted(world);
        assert!(!same_snapshots(&stepped, &before), "{case}");
        for state in [&before, &stepped, &before] {
            world
                .undo(inverse)
                .unwrap_or_else(|error| panic!("{case}: {error}"));
            assert!(same_snapshots(&sorted(world), state), "{case}");
        }
        check_ids(world);
    };
    // Undoing a link whose prefab's lamp put lamp b out, once b is under that lamp.
    let (mut world, [a, b, c], bare) = lamps();
    world.register::<PrefabRoot>().expect("registered");
    let path = || "stand.prefab".into();
    let text = r#"(entities: {
        "00000000000000f1": (),
        "00000000000000f2": (Lamp: (lit: true, watts: 60), Parent: ("00000000000000f1")),
    })"#;
    let stand = (world.assets_mut()).add_prefab(path(), path(), Some(text.into()));
    let link = PrefabRoot(stand).to_value();
    let mut add = Operation::Add {
        entity: world.id(bare).expect("alive"),
        component: "PrefabRoot".into(),
        value: link.clone(),
    };
    let mut inverse = world.apply(&mut add).expect("linked");
    assert_eq!(lit(&world, [a, b, c]), [false; 3]);
    let bulb = children(&world, bare)[0];
    world.set_parent(b, Some(bulb)).expect("no cycle");
    steps(&mut world, &mut inverse, "a link");
    world.release(inverse);
    // Redoing a delete whose undo put lamp b out, once b is under the lamp it takes.
    let (mut world, [a, b, _], _) = lamps();
    world.get_mut::<Lamp>(b).expect("a lamp").lit = false;
    let mut delete = Operation::Delete {
        entity: world.id(a).expect("alive"),
    };
    let mut inverse = world.apply(&mut delete).expect("deleted");
    world.get_mut::<Lamp>(b).expect("a lamp").lit = true;
    world.undo(&mut inverse).expect("undone");
    assert!(!world.get::<Lamp>(b).expect("a lamp").lit);
    world.set_parent(b, Some(a)).expect("no cycle");
    steps(&mut world, &mut inverse, "a delete");
    world.release(inverse);
    // Undoing a create whose root's lamp put out the one its prefab gives.
    let (mut world, ..) = lamps();
    world.register::<PrefabRoot>().expect("registered");
    let stand = (world.assets_mut()).add_prefab(path(), path(), Some(text.into()));
    let mut create = Operation::Create {
        entity: None,
        parent: None,
        components: vec![
            named("PrefabRoot", PrefabRoot(stand).to_value()),
            named("Lamp", lamp(true).to_value()),
        ],
    };
    let mut inverse = world.apply(&mut create).expect("created");
    let root = world.entity(create.entity().expect("written in"));
    let root = root.expect("alive");
    let bulb = children(&world, root)[0];
    assert!(world.get::<Lamp>(root).expect("a lamp").lit);
    assert!(!world.get::<Lamp>(bulb).expect("a lamp").lit);
    steps(&mut world, &mut inverse, "a create");
    world.release(inverse);
}

/// An undo that would relight a lamp since gone or no longer a lamp is refused, changing nothing.
#[test]
fn an_undo_that_would_set_an_exclusive_field_again_where_it_cant_is_refused_whole() {
    type Case = (&'static str, fn(&mut World, Entity), &'static str);
    let cases: [Case; 2] = [
        (
            "a despawn",
            |world, lamp| world.despawn(lamp).expect("alive"),
            "ecs.no_entity",
        ),
        (
            "a remove",
            |world, lamp| assert!(world.remove::<Lamp>(lamp).expect("alive").is_some()),
            "reflect.missing_component",
        ),
    ];
    for (case, change, code) in cases {
        let (mut world, lamps, _) = lamps();
        let mut light = Operation::Set {
            entity: world.id(lamps[2]).expect("alive"),
            component: "Lamp".into(),
            path: "lit".to_owned(),
            value: Value::Bool(true),
        };
        let mut inverse = world.apply(&mut light).expect("lit");
        change(&mut world, lamps[0]);
        let (before, version) = (sorted(&world), world.version());
        // Tried twice, because a refusal leaves the inverse as it was.
        for _ in 0..2 {
            let error = world.undo(&mut inverse).expect_err(case);
            assert_eq!(error.code(), code, "{case}: {error}");
            assert!(same_snapshots(&sorted(&world), &before), "{case}");
            assert_eq!(world.version(), version, "{case}");
        }
        world.release(inverse);
    }
}

/// An exclusive field the component lacks.
#[derive(Clone, Debug, PartialEq, crate::Reflect)]
struct Unlit {
    watts: u32,
}

impl crate::Component for Unlit {
    fn exclusive() -> Option<&'static str> {
        Some("lit")
    }
}

/// An exclusive field that isn't a `bool`.
#[derive(Clone, Debug, PartialEq, crate::Reflect)]
struct Dimmed {
    lit: u32,
}

impl crate::Component for Dimmed {
    fn exclusive() -> Option<&'static str> {
        Some("lit")
    }
}

#[test]
fn a_components_exclusive_field_is_a_bool_of_its_own() {
    let mut world = World::default();
    let described = world.types().iter().len();
    for registered in [world.register::<Unlit>(), world.register::<Dimmed>()] {
        let error = registered.expect_err("refused");
        assert_eq!(error.code(), "ecs.bad_exclusive", "{error}");
    }
    assert_eq!(world.component_types().count(), 1, "`Parent` alone");
    // Their descriptions aren't kept either, because they'd take their names.
    assert_eq!(world.types().iter().len(), described);
    world.register::<Lamp>().expect("registered");
}

/// A delete-clearing field that isn't an `Option<Entity>`.
#[derive(Clone, Debug, PartialEq, crate::Reflect)]
struct Leash {
    to: Option<Entity>,
    length: u32,
}

impl crate::Component for Leash {
    fn cleared() -> &'static [&'static str] {
        &["to", "length"]
    }
}

#[test]
fn a_field_a_delete_clears_is_an_optional_entity_of_its_own() {
    let mut world = World::default();
    let error = world.register::<Leash>().expect_err("refused");
    assert_eq!(error.code(), "ecs.bad_cleared", "{error}");
}

/// An element of [`Slots`]' list: a number and an opaque handle.
#[derive(Clone, Debug, PartialEq, crate::Reflect)]
struct Slot {
    at: u32,
    #[reflect(opaque)]
    handle: Handle,
}

/// A list of slots, and a form that may hold a handle.
#[derive(Clone, Debug, PartialEq, crate::Reflect)]
struct Slots {
    slots: Vec<Slot>,
    form: crate::reflect::fixtures::Form,
}

impl crate::Component for Slots {
    fn base() -> Option<Self> {
        Some(Self {
            slots: Vec::new(),
            form: crate::reflect::fixtures::Form::Point,
        })
    }
}

impl crate::ecs::Writable for Slots {}

/// - A set that takes an element out of a list leaves each later element its own opaque state,
///   not its predecessor's. A set that puts an element back, like an undo, does too.
/// - Undo gives back the element taken out, state included, and the variant switched from,
///   whose state the new variant lacks. Redo takes them out again.
#[test]
fn opaque_state_stays_with_its_element_and_comes_back_with_an_undo() {
    use crate::reflect::fixtures::Form;
    let mut world = World::seeded(0x5107);
    world.register::<Slots>().expect("registered");
    let slot = |at, handle| Slot {
        at,
        handle: Handle(handle),
    };
    let held = Slots {
        slots: vec![slot(1, 10), slot(2, 20), slot(3, 30)],
        form: Form::Held(Handle(7)),
    };
    let entity = world.spawn(held.clone());
    let id = world.id(entity).expect("alive");
    let set = |path: &str, value: Value| Operation::Set {
        entity: id,
        component: "Slots".into(),
        path: path.to_owned(),
        value,
    };
    let get = |world: &World| world.get::<Slots>(entity).expect("slots").clone();
    let slots = |slots: &[Slot]| Slots {
        slots: slots.to_vec(),
        form: Form::Held(Handle(7)),
    };
    let shrunk = vec![slot(1, 10), slot(3, 30)];
    let value = slots(&shrunk).to_value();
    let field = |value: &Value| match value {
        Value::Struct(fields) => fields[0].1.clone(),
        _ => unreachable!("a struct's"),
    };
    let mut inverse = world.apply(&mut set("slots", field(&value))).expect("set");
    assert_eq!(get(&world), slots(&shrunk));
    let mut first = world
        .apply(&mut set("", slots(&[slot(3, 30)]).to_value()))
        .expect("set whole");
    assert_eq!(get(&world), slots(&[slot(3, 30)]));
    world.undo(&mut first).expect("undone");
    assert_eq!(get(&world), slots(&shrunk));
    world.release(first);
    world.undo(&mut inverse).expect("undone");
    assert_eq!(get(&world), held);
    world.undo(&mut inverse).expect("redone");
    assert_eq!(get(&world), slots(&shrunk));
    world.undo(&mut inverse).expect("undone again");
    assert_eq!(get(&world), held);
    world.release(inverse);
    // An element put in leaves later ones their state, but can't make its own.
    let grown = slots(&[slot(1, 10), slot(9, 0), slot(2, 20), slot(3, 30)]);
    let Err(error) = world.apply(&mut set("slots", field(&grown.to_value()))) else {
        panic!("an opaque handle made");
    };
    assert_eq!(error.code(), "reflect.opaque", "{error}");
    assert_eq!(get(&world), held);
    // The variant switched from comes back with its handle, though the world changed since.
    let mut switched = world
        .apply(&mut set("form", Form::Point.to_value()))
        .expect("switched");
    assert_eq!(get(&world).form, Form::Point);
    let mut other = world
        .apply(&mut set("slots[0].at", Value::UInt(5)))
        .expect("set");
    world.release(other);
    world.undo(&mut switched).expect("undone");
    let back = get(&world);
    assert_eq!(back.form, Form::Held(Handle(7)));
    assert_eq!(back.slots[0], slot(5, 10), "the rest as it is now");
    world.undo(&mut switched).expect("redone");
    assert_eq!(get(&world).form, Form::Point);
    world.undo(&mut switched).expect("undone again");
    assert_eq!(get(&world).form, Form::Held(Handle(7)));
    world.release(switched);
    // A set of a field holding nothing opaque keeps no copy, because its undo needs none.
    other = world
        .apply(&mut set("slots[1].at", Value::UInt(6)))
        .expect("set");
    assert!(!other.keeps_before());
    world.release(other);
}

/// A gesture that takes out opaque state after its first set of the field undoes whole, state
/// included.
#[test]
fn a_gesture_that_takes_out_opaque_state_undoes_whole() {
    let mut world = World::seeded(0x510a);
    world.register::<Slots>().expect("registered");
    let slots = |slots: &[(u32, u32)]| Slots {
        slots: (slots.iter())
            .map(|&(at, handle)| Slot {
                at,
                handle: Handle(handle),
            })
            .collect(),
        form: crate::reflect::fixtures::Form::Point,
    };
    let start = slots(&[(1, 10), (2, 20)]);
    let entity = world.spawn(start.clone());
    let mut log = Log::default();
    for to in [&[(3, 0), (4, 0)][..], &[(3, 0)], &[(5, 0)]] {
        let set = Operation::Set {
            entity: world.id(entity).expect("alive"),
            component: "Slots".into(),
            path: String::new(),
            value: slots(to).to_value(),
        };
        log.amend(&mut world, set).expect("set");
    }
    assert_eq!(log.edits().len(), 1);
    for _ in 0..2 {
        assert!(log.undo(&mut world).expect("undone"));
        assert_eq!(world.get::<Slots>(entity), Some(&start));
        assert!(log.redo(&mut world).expect("redone"));
        assert_eq!(world.get::<Slots>(entity), Some(&slots(&[(5, 10)])));
    }
}

/// An undo rolled back leaves the inverse as before.
///
/// Its next undo still brings back the variant switched from, opaque state included.
#[test]
fn an_undo_rolled_back_still_brings_back_opaque_state() {
    use crate::reflect::fixtures::Form;
    let mut world = World::seeded(0x5109);
    world.register::<Slots>().expect("registered");
    let entity = world.spawn(Slots {
        slots: Vec::new(),
        form: Form::Held(Handle(7)),
    });
    let id = world.id(entity).expect("alive");
    let mut point = Operation::Set {
        entity: id,
        component: "Slots".into(),
        path: "form".to_owned(),
        value: Form::Point.to_value(),
    };
    let mut switched = world.apply(&mut point).expect("switched");
    let form = |world: &World| world.get::<Slots>(entity).expect("slots").form.clone();
    world.undo(&mut switched).expect("undone");
    assert_eq!(form(&world), Form::Held(Handle(7)));
    world.roll_back(&mut switched).expect("rolled back");
    assert_eq!(form(&world), Form::Point);
    assert!(switched.keeps_before());
    world.undo(&mut switched).expect("undone");
    assert_eq!(form(&world), Form::Held(Handle(7)));
    world.release(switched);
}

/// A form that may hold a handle, a list of slots, a slot and a turn. Code changes all freely.
#[derive(Clone, Debug, PartialEq, crate::Reflect)]
struct Rigged {
    form: crate::reflect::fixtures::Form,
    slots: Vec<Slot>,
    cursor: Slot,
    turn: Quat,
}

impl crate::Component for Rigged {
    fn base() -> Option<Self> {
        None
    }
}

impl crate::ecs::Writable for Rigged {}

/// Undoing a set that switched away from a variant with opaque state restores only that field,
/// state included.
///
/// The rest of the component stays as code left it: a swapped-in handle, a grown list of elements
/// no value could make, a non-unit turn a set would refuse. A set keeps the component for its undo
/// only where it may drop opaque state: a variant switch or a list of another length.
#[test]
fn an_undo_from_the_component_kept_puts_back_its_field_alone() {
    use crate::reflect::fixtures::Form;
    let mut world = World::seeded(0x5108);
    world.register::<Rigged>().expect("registered");
    let slot = |at, handle| Slot {
        at,
        handle: Handle(handle),
    };
    let entity = world.spawn(Rigged {
        form: Form::Held(Handle(7)),
        slots: vec![slot(1, 10)],
        cursor: slot(0, 50),
        turn: Quat::IDENTITY,
    });
    let id = world.id(entity).expect("alive");
    let set = |path: &str, value: Value| Operation::Set {
        entity: id,
        component: "Rigged".into(),
        path: path.to_owned(),
        value,
    };
    let mut switched = world
        .apply(&mut set("form", Form::Point.to_value()))
        .expect("switched");
    assert!(switched.keeps_before());
    let rigged = world.get_mut::<Rigged>(entity).expect("rigged");
    rigged.cursor.handle = Handle(77);
    rigged.slots.push(slot(2, 20));
    rigged.turn = Quat::from_xyzw(0.0, 0.0, 0.0, 2.0);
    world.undo(&mut switched).expect("undone");
    let rigged = world.get::<Rigged>(entity).expect("rigged");
    assert_eq!(rigged.form, Form::Held(Handle(7)));
    assert_eq!(rigged.cursor, slot(0, 77), "the handle code swapped in");
    assert_eq!(
        rigged.slots,
        [slot(1, 10), slot(2, 20)],
        "the list code grew"
    );
    assert_eq!(rigged.turn, Quat::from_xyzw(0.0, 0.0, 0.0, 2.0));
    world.undo(&mut switched).expect("redone");
    assert_eq!(
        world.get::<Rigged>(entity).expect("rigged").form,
        Form::Point
    );
    world.release(switched);
    // With the same length and variants, nothing opaque can go, so nothing's kept.
    let slots = vec![slot(3, 0), slot(4, 0)];
    let same = |slots: &[Slot]| Value::List(slots.iter().map(Reflect::to_value).collect());
    let mut kept = world.apply(&mut set("slots", same(&slots))).expect("set");
    assert!(!kept.keeps_before());
    world.release(kept);
    let cursor = slot(5, 0).to_value();
    kept = world.apply(&mut set("cursor", cursor)).expect("set");
    assert!(!kept.keeps_before());
    world.release(kept);
    let rigged = world.get::<Rigged>(entity).expect("rigged");
    assert_eq!(rigged.slots, [slot(3, 10), slot(4, 20)]);
    assert_eq!(rigged.cursor, slot(5, 77));
    // A set to a shorter list, or a variant switch, keeps the component.
    kept = world
        .apply(&mut set("slots", same(&slots[..1])))
        .expect("set");
    assert!(kept.keeps_before());
    world.release(kept);
    kept = world
        .apply(&mut set("form", Form::Circle(1.0).to_value()))
        .expect("set");
    assert!(
        !kept.keeps_before(),
        "switched from a variant holding nothing opaque"
    );
    world.release(kept);
    // In a list of another length, a removed element's state passes to the next, because the
    // values can't tell them apart.
    let list = vec![slot(1, 10), slot(2, 20), slot(3, 30)];
    let set_to = list.with_value(&same(&[slot(1, 0), slot(9, 0)]));
    assert_eq!(set_to.expect("set"), [slot(1, 10), slot(9, 20)]);
}

/// A world with an instance of a prefab: its root, then its entities `b`, `c` and `d`, `d` under
/// `b`. Each has a `Transform`.
fn instance() -> (World, Prefab, [Entity; 4]) {
    let mut world = World::seeded(31);
    world.register::<Transform>().expect("registered");
    let part = |n: u32, up: &str| format!("\"{n:016x}\": ({up}Transform: ()),\n");
    let under = |n: u32| format!("Parent: (\"{n:016x}\"), ");
    let parts = [
        (1, String::new()),
        (2, under(1)),
        (3, under(1)),
        (4, under(2)),
    ];
    let parts = parts.map(|(n, up)| part(n, &up)).concat();
    let (path, text) = ("parts.prefab", format!("(entities: {{\n{parts}}})\n"));
    let assets = world.assets_mut();
    let prefab = assets.add_prefab(path.into(), path.into(), Some(text.into()));
    let root = prefab.spawn(&mut world, Transform::IDENTITY).expect("made");
    let root_id = world.id(root).expect("alive");
    let of = |n| crate::ecs::linked(root_id, EntityId::new(n).expect("not zero")).expect("an ID");
    let [b, c, d] = [2, 3, 4].map(|n| world.entity(of(n)).expect("spawned"));
    (world, prefab, [root, b, c, d])
}

/// An unlink undoes with the instance's entities as code had them when it ran: moved out, gone or
/// without a component. What changes after it still refuses the undo.
#[test]
fn an_unlink_undone_takes_the_entities_as_the_unlink_found_them() {
    type Change = fn(&mut World, [Entity; 4]);
    let moved: Change = |world, [_, b, ..]| {
        world.set_parent(b, None).expect("no cycle");
    };
    let gone: Change = |world, [_, b, ..]| world.despawn(b).expect("alive");
    let stripped: Change = |world, [root, _, c, _]| {
        for entity in [root, c] {
            world.remove::<Transform>(entity).expect("alive");
        }
    };
    let moved_on: Change = |world, [_, b, c, _]| {
        world.set_parent(b, Some(c)).expect("no cycle");
    };
    for (before, after, refused) in [
        (moved, moved_on, codes::ECS_PREFAB_PARENT),
        (moved, gone, codes::ECS_PREFAB_MISSING),
        (gone, stripped, codes::ECS_PREFAB_MISSING),
        (stripped, moved, codes::ECS_PREFAB_PARENT),
    ] {
        let (mut world, prefab, all) = instance();
        let root = all[0];
        before(&mut world, all);
        let content = world.hash().content;
        let mut log = Log::default();
        let unlink = Operation::Unlink {
            entity: world.id(root).expect("alive"),
        };
        log.apply(&mut world, unlink).expect("unlinked");
        for _ in 0..2 {
            assert!(log.undo(&mut world).expect("linked again"));
            assert_eq!(world.get::<PrefabRoot>(root), Some(&PrefabRoot(prefab)));
            assert_eq!(world.hash().content, content);
            assert!(log.redo(&mut world).expect("unlinked again"));
            assert_eq!(world.get::<PrefabRoot>(root), None);
        }
        after(&mut world, all);
        let content = world.hash().content;
        let error = log.undo(&mut world).expect_err("changed since");
        assert_eq!(error.code(), refused, "{error}");
        assert_eq!(world.hash().content, content, "nothing changed");
    }
}

/// An edit that puts a prefab's entity back under its instance undoes, as code had moved it out.
/// It doesn't once another author's link took the entity into an instance.
#[test]
fn a_reparent_into_an_instance_is_undone_unless_another_author_linked_it_since() {
    let (mut world, prefab, [root, b, ..]) = instance();
    let [root_id, b_id] = [root, b].map(|entity| world.id(entity).expect("alive"));
    let (mut mine, mut theirs) = (Log::default(), Log::default());
    let into = Operation::Reparent {
        entity: b_id,
        parent: Some(root_id),
    };
    world.set_parent(b, None).expect("no cycle");
    mine.apply(&mut world, into.clone()).expect("put back");
    for _ in 0..2 {
        assert!(mine.undo(&mut world).expect("moved out again"));
        assert_eq!(world.parent(b).expect("alive"), None);
        assert!(mine.redo(&mut world).expect("put back again"));
        assert_eq!(world.parent(b).expect("alive"), Some(root));
    }
    mine.undo(&mut world).expect("moved out again");
    let unlink = Operation::Unlink { entity: root_id };
    theirs.apply(&mut world, unlink).expect("unlinked");
    mine.apply(&mut world, into).expect("of its own");
    let link = Operation::Link {
        entity: root_id,
        prefab,
    };
    theirs.apply(&mut world, link).expect("linked");
    let error = mine.undo(&mut world).expect_err("the instance's since");
    assert_eq!(error.code(), codes::ECS_PREFAB_ENTITY, "{error}");
    assert_eq!(world.parent(b).expect("alive"), Some(root));
}

/// A duplicate copies an instance's entity that code moved above the instance's root, up to the
/// very entity it copies. The copy is the copied instance's, under the ID its root's mixes.
#[test]
fn a_duplicate_copies_an_instances_entity_moved_above_its_root() {
    // The entity duplicated, by its place among those below: the group, or the moved entity.
    for of in [0, 1] {
        let (mut world, prefab, [root, b, c, d]) = instance();
        let [group, shelf] = [(); 2].map(|()| world.spawn(Transform::IDENTITY));
        for (child, up) in [(b, group), (shelf, b), (root, shelf)] {
            world.set_parent(child, Some(up)).expect("no cycle");
        }
        let mut duplicate = Operation::Duplicate {
            entity: world.id([group, b][of]).expect("alive"),
            copies: Vec::new(),
        };
        let mut redo = round_trip(&mut world, duplicate.clone());
        world.release(redo);
        redo = world.apply(&mut duplicate).expect("copied");
        let Operation::Duplicate { copies, .. } = &duplicate else {
            unreachable!("applied as it was")
        };
        let copies: Vec<EntityId> = copies.clone();
        let copied = |world: &World, id| world.entity(id).expect("alive");
        let root_id = *copies.last().expect("the root's");
        let new_root = copied(&world, root_id);
        assert_eq!(
            copies.len(),
            3,
            "the group's or b's, the shelf's and the root's"
        );
        assert_eq!(duplicate.entity(), Some(copies[0]));
        assert_eq!(world.get::<PrefabRoot>(new_root), Some(&PrefabRoot(prefab)));
        let of_new = |n| {
            let id = crate::ecs::linked(root_id, EntityId::new(n).expect("not zero"));
            copied(&world, id.expect("an ID"))
        };
        let [new_b, new_c, new_d] = [2, 3, 4].map(of_new);
        // The copy of the entity duplicated comes first, though the instance gives b.
        let [first, new_shelf] = [0, 1].map(|at| copied(&world, copies[at]));
        let up = |entity| world.parent(entity).expect("alive");
        match of {
            0 => assert_eq!((up(first), up(new_b)), (None, Some(first))),
            _ => assert_eq!((first, up(new_b)), (new_b, Some(group))),
        }
        assert_eq!(
            [up(new_shelf), up(new_root)],
            [Some(new_b), Some(new_shelf)]
        );
        assert_eq!([up(new_c), up(new_d)], [Some(new_root), Some(new_b)]);
        assert_eq!([up(c), up(d)], [Some(root), Some(b)], "the originals'");
        // Applied again under the IDs it wrote in, as a replay does, it makes the same.
        let after = world.hash().content;
        world.undo(&mut redo).expect("undone");
        world.release(redo);
        redo = world.apply(&mut duplicate).expect("copied again");
        assert_eq!(world.hash().content, after);
        world.undo(&mut redo).expect("undone");
        world.release(redo);
        // Its own copy's ID is only the one the instance's copy gives it.
        if let Operation::Duplicate { copies, .. } = &mut duplicate {
            copies[0] = EntityId::new(0x77).expect("not zero");
        }
        match (of, world.apply(&mut duplicate)) {
            (0, Ok(redo)) => world.release(redo),
            (1, Err(refused)) => assert_eq!(refused.code(), codes::OPS_BAD_COPIES),
            _ => panic!("the group's copy takes any ID, and b's one alone"),
        }
        check_ids(&world);
        check_links(&world);
    }
}

/// Adds the prefab `name` of entities with these local IDs, their parents' and components, the
/// first the root.
fn prefab(world: &mut World, name: &str, parts: &[(u32, Option<u32>, &str)]) -> Prefab {
    let text = parts_text(parts);
    let assets = world.assets_mut();
    assets.add_prefab(name.into(), name.into(), Some(text))
}

fn parts_text(parts: &[(u32, Option<u32>, &str)]) -> Arc<str> {
    let parts = parts.iter().map(|(n, up, row)| {
        let up = up.map_or(String::new(), |up| format!("Parent: (\"{up:016x}\"), "));
        format!("\"{n:016x}\": ({up}{row}),\n")
    });
    let parts: String = parts.collect();
    format!("(entities: {{\n{parts}}})\n").into()
}

/// A world that holds prefabs' instances, with prefabs `lamp` and `post`.
fn prefabs() -> (World, [Prefab; 2]) {
    let mut world = World::seeded(32);
    world.register::<Transform>().expect("registered");
    world.register::<Name>().expect("registered");
    world.register::<PrefabRoot>().expect("registered");
    let named = "Name: (\"part\")";
    let lamp = prefab(&mut world, "lamp", &[(1, None, named), (2, Some(1), "")]);
    let post = prefab(&mut world, "post", &[(1, None, ""), (3, Some(1), named)]);
    (world, [lamp, post])
}

/// The operation that gives `entity` a `PrefabRoot`, or sets the one it has.
fn to_prefab(world: &World, entity: Entity, prefab: Prefab) -> Operation {
    let id = world.id(entity).expect("alive");
    let component = "PrefabRoot".into();
    match world.get::<PrefabRoot>(entity) {
        None => Operation::Add {
            entity: id,
            component,
            value: PrefabRoot(prefab).to_value(),
        },
        Some(_) => Operation::Set {
            entity: id,
            component,
            path: "0".into(),
            value: Value::Prefab(prefab),
        },
    }
}

/// Creates an entity of the scene's own under `parent`, as an edit of `log`.
#[cfg(feature = "dev")]
fn create_under(world: &mut World, log: &mut Log, id: u64, parent: Entity) -> Entity {
    let id = EntityId::new(id).expect("not zero");
    let create = Operation::Create {
        entity: Some(id),
        parent: world.id(parent),
        components: Vec::new(),
    };
    log.apply(world, create).expect("made");
    world.entity(id).expect("made")
}

/// A link or a change of prefab isn't undone over another author's unlink or link of the instance.
///
/// Forced, it takes out only what it gave. The scene's own entities stay, though the other author
/// saved them as a prefab, and each goes back under the parent it had.
#[cfg(feature = "dev")]
#[test]
fn a_link_undone_over_another_authors_takes_out_only_what_it_gave() {
    for swaps in [false, true] {
        let (mut world, [lamp, post]) = prefabs();
        let root = match swaps {
            true => lamp.spawn(&mut world, Transform::IDENTITY).expect("made"),
            false => world.spawn(Transform::IDENTITY),
        };
        let root_id = world.id(root).expect("alive");
        let top = world.children(root).expect("alive").next();
        let (mut mine, mut theirs) = (Log::default(), Log::default());
        let hat = create_under(&mut world, &mut theirs, 0x777, top.unwrap_or(root));
        let change = to_prefab(&world, root, post);
        mine.apply(&mut world, change).expect("linked");
        let refuses = |world: &mut World, log: &mut Log| {
            let before = world.dump();
            let error = log.undo(world).expect_err("theirs since");
            assert_eq!(error.code(), codes::OPS_OVERWRITES, "{error}");
            assert_eq!(world.dump(), before);
        };

        let unlink = Operation::Unlink { entity: root_id };
        theirs.apply(&mut world, unlink).expect("unlinked");
        refuses(&mut world, &mut mine);
        let kid = create_under(&mut world, &mut theirs, 0x888, root);
        let text = world.save_prefab(root).expect("saved");
        let assets = world.assets_mut();
        let saved = assets.add_prefab("saved".into(), "saved".into(), Some(text.into()));
        let link = Operation::Link {
            entity: root_id,
            prefab: saved,
        };
        theirs.apply(&mut world, link).expect("linked");
        refuses(&mut world, &mut mine);

        let after = world.dump();
        assert!(mine.undo_forced(&mut world).expect("forced"));
        let link = world.get::<PrefabRoot>(root);
        assert_eq!(link.copied(), swaps.then_some(PrefabRoot(lamp)));
        assert_eq!(world.parent(hat).ok(), Some(Some(top.unwrap_or(root))));
        assert_eq!(world.parent(kid).ok(), Some(Some(root)));
        refuses(&mut world, &mut theirs);
        assert!(mine.redo(&mut world).expect("redone"));
        assert_eq!(world.dump(), after);
        check_ids(&world);
        check_links(&world);
    }
}

/// A change of prefab isn't undone where another author made its root again, until that author
/// undoes it. The entities to put back were under the root that went.
#[test]
fn a_change_of_prefab_undone_on_a_root_made_again_is_refused() {
    let (mut world, [lamp, post]) = prefabs();
    let root = lamp.spawn(&mut world, Transform::IDENTITY).expect("made");
    let entity = world.id(root).expect("alive");
    let (mut mine, mut theirs) = (Log::default(), Log::default());
    let change = to_prefab(&world, root, post);
    mine.apply(&mut world, change).expect("changed");
    let again = [
        Operation::Delete { entity },
        Operation::Create {
            entity: Some(entity),
            parent: None,
            components: vec![("PrefabRoot".into(), PrefabRoot(post).to_value())],
        },
    ];
    for edit in again {
        theirs.apply(&mut world, edit).expect("applied");
    }
    let before = world.dump();
    let error = mine.undo(&mut world).expect_err("another root");
    assert_eq!(error.code(), codes::OPS_ENTITY_OUT, "{error}");
    assert_eq!(world.dump(), before);
    for _ in 0..2 {
        assert!(theirs.undo(&mut world).expect("undone"));
    }
    assert!(mine.undo(&mut world).expect("undone"));
    assert_eq!(world.get::<PrefabRoot>(root), Some(&PrefabRoot(lamp)));
    check_ids(&world);
    check_links(&world);
}

/// An undo or redo that puts back what its edit took out waits while another author's edit keeps
/// out the entity it goes under, or on. Once nothing can bring that back, it's dropped.
#[test]
fn a_step_waits_for_the_entity_another_authors_edit_took_out() {
    for case in 0..5 {
        let (mut world, [lamp, post]) = prefabs();
        let root = lamp.spawn(&mut world, Transform::IDENTITY).expect("made");
        let part = world.children(root).expect("alive").next().expect("one");
        let [entity, under] = [root, part].map(|entity| world.id(entity).expect("alive"));
        let own = EntityId::new(0x777).expect("not zero");
        let create = |parent| Operation::Create {
            entity: Some(own),
            parent: Some(parent),
            components: vec![named("Name", Name("own".into()).to_value())],
        };
        let component = "Name".into();
        let change = to_prefab(&world, root, post);
        let delete = |entity| Operation::Delete { entity };
        // The author's edit, whether it's the redo that waits, and the other author's.
        let (edits, redoes, theirs) = match case {
            0 => (vec![create(under), delete(own)], false, change),
            1 => (vec![create(under)], true, change),
            2 => (
                vec![Operation::Remove { entity, component }],
                false,
                delete(entity),
            ),
            3 => (
                vec![change, Operation::Unlink { entity }],
                false,
                delete(entity),
            ),
            _ => (vec![change], false, delete(entity)),
        };
        let (mut mine, mut other) = (Log::default(), Log::default());
        if case == 2 {
            // One that the prefab doesn't give, which an edit may take away.
            mine.apply(&mut world, Operation::Unlink { entity })
                .expect("unlinked");
        }
        let mut states = vec![world.dump()];
        for edit in edits {
            mine.apply(&mut world, edit).expect("applied");
            states.push(world.dump());
        }
        let (now, then) = (
            states[states.len() - 1].clone(),
            states[states.len() - 2].clone(),
        );
        let step = |log: &mut Log, world: &mut World| match redoes {
            true => log.redo(world),
            false => log.undo(world),
        };
        if redoes {
            assert!(mine.undo(&mut world).expect("undone"));
        }
        other.apply(&mut world, theirs).expect("applied");
        let before = world.dump();
        for forced in [false, true] {
            let refused = match (forced, redoes) {
                (true, true) => mine.redo_forced(&mut world),
                (true, false) => mine.undo_forced(&mut world),
                (false, _) => step(&mut mine, &mut world),
            };
            let error = refused.expect_err("it's out");
            assert_eq!(error.code(), codes::OPS_ENTITY_OUT, "{case}: {error}");
            assert_eq!(world.dump(), before, "{case}");
        }
        assert!(other.undo(&mut world).expect("back"));
        assert!(step(&mut mine, &mut world).expect("stepped"), "{case}");
        assert_eq!(world.dump(), if redoes { now } else { then }, "{case}");

        // Out again, and for good.
        match redoes {
            true => mine.undo(&mut world),
            false => mine.redo(&mut world),
        }
        .expect("stepped back");
        assert!(other.redo_forced(&mut world).expect("out again"));
        other.clear(&mut world);
        let error = step(&mut mine, &mut world).expect_err("gone");
        assert_eq!(error.code(), codes::ECS_NO_ENTITY, "{case}: {error}");
        assert_eq!(crate::ecs::id::vacated(&world), mine.kept(), "{case}");
        check_ids(&world);
        check_links(&world);
    }
}

/// A redo doesn't link an entity again that an instance gives since, as no edit may.
#[test]
fn a_link_isnt_redone_on_an_entity_an_instance_gives_since() {
    let (mut world, [lamp, post]) = prefabs();
    let root = lamp.spawn(&mut world, Transform::IDENTITY).expect("made");
    let entity = world.id(root).expect("alive");
    let part = world.children(root).expect("alive").next().expect("one");
    let (mut mine, mut theirs) = (Log::default(), Log::default());
    let unlink = Operation::Unlink { entity };
    theirs.apply(&mut world, unlink).expect("unlinked");
    let link = to_prefab(&world, part, post);
    mine.apply(&mut world, link).expect("linked");
    assert!(mine.undo(&mut world).expect("undone"));
    assert!(theirs.undo(&mut world).expect("the instance's again"));
    let before = world.dump();
    let error = mine.redo(&mut world).expect_err("the instance's");
    assert_eq!(error.code(), codes::ECS_PREFAB_ENTITY, "{error}");
    assert_eq!(world.dump(), before);
    let text = world.save_scene(&[root]).expect("saved");
    world.emptied().load_scene(&text).expect("loads");
}

/// A create isn't undone once an instance gives what it made, as no edit may delete that. Another
/// instance around that one, whose prefab doesn't load, makes no difference.
#[test]
fn a_create_isnt_undone_of_an_entity_an_instance_gives_since() {
    let (mut world, [lamp, post]) = prefabs();
    let top = post.spawn(&mut world, Transform::IDENTITY).expect("made");
    let root = lamp.spawn(&mut world, Transform::IDENTITY).expect("made");
    world.set_parent(root, Some(top)).expect("no cycle");
    let entity = world.id(root).expect("alive");
    let part = world.children(root).expect("alive").next().expect("one");
    let part = world.id(part).expect("alive");
    let (mut mine, mut theirs) = (Log::default(), Log::default());
    let unlink = Operation::Unlink { entity };
    theirs.apply(&mut world, unlink).expect("unlinked");
    let create = Operation::Create {
        entity: Some(part),
        parent: Some(entity),
        components: vec![named("Transform", Transform::IDENTITY.to_value())],
    };
    for edit in [Operation::Delete { entity: part }, create] {
        mine.apply(&mut world, edit).expect("applied");
    }
    assert!(theirs.undo(&mut world).expect("the instance's again"));
    #[cfg(feature = "dev")]
    let mended = unloadable(&mut world, post);
    let before = world.dump();
    let error = mine.undo(&mut world).expect_err("the instance's");
    assert_eq!(error.code(), codes::ECS_PREFAB_ENTITY, "{error}");
    assert_eq!(world.dump(), before);
    #[cfg(feature = "dev")]
    world.assets_mut().set_prefab_text(post, mended);
    let text = world.save_scene(&[top]).expect("saved");
    world.emptied().load_scene(&text).expect("loads");
}

/// The undo of a create that was redone takes out neither an entity that the instance took in, which
/// another author had set, nor what that author put under it.
#[cfg(feature = "dev")]
#[test]
fn a_create_undone_again_leaves_what_its_instance_took_in() {
    let (mut world, _) = prefabs();
    let whole = [(1, None, ""), (5, Some(1), "")];
    let body = prefab(&mut world, "body", &whole);
    let (mut mine, mut theirs) = (Log::default(), Log::default());
    let entity = EntityId::new(0x500).expect("not zero");
    let create = Operation::Create {
        entity: Some(entity),
        parent: None,
        components: vec![named("PrefabRoot", PrefabRoot(body).to_value())],
    };
    mine.apply(&mut world, create).expect("made");
    let root = world.entity(entity).expect("made");
    let arm = world.children(root).expect("alive").next().expect("one");
    // The part is the other author's once the prefab's file drops it from an unlinked instance.
    let unlink = Operation::Unlink { entity };
    theirs.apply(&mut world, unlink).expect("unlinked");
    refile(&mut world, body, parts_text(&whole[..1]));
    assert!(theirs.undo(&mut world).expect("linked again"));
    let out = Operation::Reparent {
        entity: world.id(arm).expect("alive"),
        parent: None,
    };
    theirs.apply(&mut world, out).expect("moved");
    let own = create_under(&mut world, &mut theirs, 0x501, arm);

    assert!(mine.undo(&mut world).expect("undone"));
    assert!(world.contains(arm) && world.contains(own));
    refile(&mut world, body, parts_text(&whole));
    assert!(mine.redo(&mut world).expect("redone"));
    assert_eq!(world.parent(arm).expect("alive"), Some(root));
    let before = world.dump();
    for (forced, code) in [
        (false, codes::OPS_OVERWRITES),
        (true, codes::ECS_HAS_CHILDREN),
    ] {
        let undone = match forced {
            true => mine.undo_forced(&mut world),
            false => mine.undo(&mut world),
        };
        assert_eq!(undone.expect_err("another's").code(), code);
        assert_eq!(world.dump(), before);
    }
    assert!(theirs.undo(&mut world).expect("undone"));
}

/// Has `prefab`'s file name a component of its root that no type has, as after a rebuild takes one
/// away. Returns its text before.
#[cfg(feature = "dev")]
fn unloadable(world: &mut World, prefab: Prefab) -> Arc<str> {
    unloadable_by(world, prefab, "Gone: ()")
}

/// [`unloadable`], by giving the root `component`, which no type takes.
#[cfg(feature = "dev")]
fn unloadable_by(world: &mut World, prefab: Prefab, component: &str) -> Arc<str> {
    let text = world.assets().prefab_text(prefab).cloned();
    let text = text.expect("a prefab's text");
    let gone = text.replacen(": (", &format!(": ({component}, "), 1);
    world.assets_mut().set_prefab_text(prefab, gone.into());
    text
}

/// A component that a rebuild gave a field without a default.
#[cfg(feature = "dev")]
#[derive(Clone, crate::Component)]
#[reflect(name = "Shaded")]
struct Shaded {
    lit: bool,
    shade: Prefab,
}

/// Undos and redos go ahead where an instance's prefab doesn't load, which counts as what it was
/// made from. Refused, their edits would be lost for good.
#[cfg(feature = "dev")]
#[test]
fn steps_go_ahead_around_an_instance_whose_prefab_doesnt_load() {
    for component in ["Gone: ()", "Shaded: (lit: true)"] {
        steps_go_ahead_where_a_prefab_holds(component);
    }
}

#[cfg(feature = "dev")]
fn steps_go_ahead_where_a_prefab_holds(component: &str) {
    let (mut world, [lamp, post]) = prefabs();
    world.register::<Shaded>().expect("registered");
    let arm = prefab(&mut world, "arm", &[(1, None, ""), (7, Some(1), "")]);
    let root = lamp.spawn(&mut world, Transform::IDENTITY).expect("made");
    let part = world.children(root).expect("alive").next().expect("one");
    let own = post.spawn(&mut world, Transform::IDENTITY).expect("made");
    let [top, under, entity] = [root, part, own].map(|entity| world.id(entity).expect("alive"));
    let made = EntityId::new(0x777).expect("not zero");
    let create = |entity, parent, components| Operation::Create {
        entity,
        parent,
        components,
    };
    let link = vec![named("PrefabRoot", PrefabRoot(lamp).to_value())];
    let edits = [
        Operation::Reparent {
            entity,
            parent: Some(under),
        },
        create(None, Some(top), Vec::new()),
        create(Some(made), Some(under), link),
        Operation::Add {
            entity: under,
            component: "Name".into(),
            value: Name("own".into()).to_value(),
        },
        // To the one it links.
        to_prefab(&world, own, post),
        to_prefab(&world, own, arm),
        Operation::Unlink { entity },
        Operation::Delete { entity: made },
        Operation::Unlink { entity: top },
    ];
    let mut log = Log::default();
    let mut states = vec![world.dump()];
    for edit in edits {
        log.apply(&mut world, edit).expect("applied");
        states.push(world.dump());
    }
    let mended = unloadable_by(&mut world, lamp, component);
    for text in [None, Some(mended)] {
        for before in states.iter().rev().skip(1) {
            assert!(log.undo(&mut world).expect("undone"));
            assert_eq!(&world.dump(), before);
        }
        for after in &states[1..] {
            assert!(log.redo(&mut world).expect("redone"));
            assert_eq!(&world.dump(), after);
        }
        if let Some(text) = text {
            world.assets_mut().set_prefab_text(lamp, text);
        }
    }

    // An author may unlink such an instance, so the undo links it again.
    assert!(log.undo(&mut world).expect("undone"));
    unloadable_by(&mut world, lamp, component);
    let before = world.dump();
    let unlink = Operation::Unlink { entity: top };
    log.apply(&mut world, unlink).expect("unlinked");
    assert!(log.undo(&mut world).expect("linked again"));
    assert_eq!(world.dump(), before);

    // One that an edit took out takes what its prefab's file changed meanwhile.
    let delete = Operation::Delete { entity: top };
    log.apply(&mut world, delete).expect("deleted");
    let grown = [(1, None, ""), (2, Some(1), ""), (8, Some(1), "")];
    refile(&mut world, lamp, parts_text(&grown));
    assert!(log.undo(&mut world).expect("back"));
    let given = world.given_by(top, lamp);
    assert!(given.iter().all(|&id| world.entity(id).is_some()));
    check_saves(&world);
}

/// Spawns an entity under another, and returns that one and a delete of the first. Once that one is
/// gone, the delete's undo is refused.
fn stood(world: &mut World) -> (Entity, Operation) {
    let [stand, kept] = [(); 2].map(|()| world.spawn(()));
    world.set_parent(kept, Some(stand)).expect("no cycle");
    let entity = world.id(kept).expect("alive");
    (stand, Operation::Delete { entity })
}

/// Undoes `log`'s last edit, which is refused as an entity is gone, and checks that nothing changed.
fn refused_whole(world: &mut World, log: &mut Log) {
    let before = (world.dump(), sorted(world));
    let error = log.undo(world).expect_err("an entity is gone");
    assert_eq!(error.code(), codes::ECS_NO_ENTITY, "{error}");
    assert_eq!(world.dump(), before.0);
    assert!(same_snapshots(&sorted(world), &before.1));
    assert_eq!((log.kept(), crate::ecs::id::vacated(world)), (0, 0));
    check_ids(world);
    check_links(world);
}

/// An undo refused partway takes back a component that it gave an instance's entity, though no edit
/// may take that one away.
#[test]
fn an_undo_refused_partway_takes_back_what_an_instance_gives_since() {
    let (mut world, [lamp, _]) = prefabs();
    let root = lamp.spawn(&mut world, Transform::IDENTITY).expect("made");
    let entity = world.id(root).expect("alive");
    let (mut mine, mut theirs) = (Log::default(), Log::default());
    world.remove::<Name>(root).expect("alive");
    let unlink = Operation::Unlink { entity };
    theirs.apply(&mut world, unlink).expect("unlinked");
    world.insert(root, Name("own".into())).expect("alive");
    let (stand, delete) = stood(&mut world);
    let component = "Name".into();
    let edit = vec![delete, Operation::Remove { entity, component }];
    mine.apply_all(&mut world, edit).expect("applied");
    assert!(theirs.undo(&mut world).expect("linked again"));
    world.despawn(stand).expect("alive");
    refused_whole(&mut world, &mut mine);
}

/// An undo refused partway leaves an entity that code moved out of the instance it gives back,
/// where the prefab's file moves it back in.
#[cfg(feature = "dev")]
#[test]
fn an_undo_refused_partway_leaves_what_it_moved_into_an_instance() {
    let (mut world, _) = prefabs();
    let parts = |up| parts_text(&[(1, None, ""), (2, Some(1), ""), (3, Some(up), "")]);
    let arm = prefab(&mut world, "arm", &[(1, None, "")]);
    world.assets_mut().set_prefab_text(arm, parts(2));
    let root = arm.spawn(&mut world, Transform::IDENTITY).expect("made");
    let elbow = world.children(root).expect("alive").next().expect("one");
    world.set_parent(elbow, None).expect("no cycle");
    let (stand, delete) = stood(&mut world);
    let entity = world.id(root).expect("alive");
    let mut log = Log::default();
    let edit = vec![delete, Operation::Delete { entity }];
    log.apply_all(&mut world, edit).expect("deleted");
    refile(&mut world, arm, parts(1));
    world.despawn(stand).expect("alive");
    refused_whole(&mut world, &mut log);
}

/// Has `prefab`'s file hold `text`, and its instances take it.
#[cfg(feature = "dev")]
fn refile(world: &mut World, prefab: Prefab, text: Arc<str>) {
    let refits = world.refits(prefab, &text).expect("loads");
    world.refit_prefab(refits);
    world.assets_mut().set_prefab_text(prefab, text);
}

/// Checks that a save of the whole world loads as the world is, and returns its text.
#[cfg(feature = "dev")]
#[track_caller]
fn check_saves(world: &World) -> String {
    let all: Vec<Entity> = world.query::<Entity>().collect();
    let text = world.save_entities(&all).expect("saves");
    let mut read = world.emptied();
    read.load_scene(&text).expect("loads");
    assert_eq!(read.dump(), world.dump());
    text
}

/// An instance takes in an entity that its prefab's file gives and the world has already: under its
/// parent there, with the components it lacks. What it has stays its own, so a save loads as the
/// world is.
///
/// The file gives it with the instance in the world, or out of it until an undo. There, one that
/// links otherwise takes the prefab's link.
#[cfg(feature = "dev")]
#[test]
fn an_instance_takes_in_what_its_prefab_gives_that_the_world_has() {
    type Change = fn(&mut World, [Entity; 3]);
    let places: [Change; 4] = [
        |_, _| (),
        |world, [_, arm, hand]| {
            world.set_parent(arm, None).expect("no cycle");
            world.set_parent(hand, None).expect("no cycle");
        },
        // Around the instance itself.
        |world, [root, arm, _]| {
            let up = world.spawn(());
            world.set_parent(arm, None).expect("no cycle");
            world.set_parent(up, Some(arm)).expect("no cycle");
            world.set_parent(root, Some(up)).expect("no cycle");
        },
        |world, [_, arm, hand]| {
            world.set_parent(hand, None).expect("no cycle");
            world.set_parent(arm, Some(hand)).expect("no cycle");
        },
    ];
    for (at, place) in places.into_iter().enumerate() {
        for (way, linked) in [(0, true), (1, true), (2, true), (1, false), (2, false)] {
            let (mut world, [_, post]) = prefabs();
            let bare = [
                (1, None, ""),
                (5, Some(1), "PrefabRoot: (\"post\")"),
                (6, Some(5), ""),
            ];
            let body = prefab(&mut world, "body", &bare);
            let root = body.spawn(&mut world, Transform::IDENTITY).expect("made");
            let entity = world.id(root).expect("alive");
            let arm = world.children(root).expect("alive").next().expect("one");
            let hand = world.children(arm).expect("alive").last().expect("two");
            // The world keeps them, as an unlink made them its own when the file dropped them.
            let mut log = Log::default();
            let unlink = Operation::Unlink { entity };
            log.apply(&mut world, unlink).expect("unlinked");
            refile(&mut world, body, parts_text(&bare[..1]));
            assert!(log.undo(&mut world).expect("linked again"));
            place(&mut world, [root, arm, hand]);
            world.insert(hand, Name("own".into())).expect("alive");
            let was = check_saves(&world);

            let out = match way {
                0 => None,
                1 => Some(Operation::Delete { entity }),
                _ => Some(to_prefab(&world, root, post)),
            };
            if let Some(out) = out.clone() {
                log.apply(&mut world, out).expect("out");
            }
            let row = match linked {
                true => "PrefabRoot: (\"post\"), Transform: ()",
                false => "Transform: ()",
            };
            let whole = [
                (1, None, ""),
                (5, Some(1), row),
                (6, Some(5), "Name: (\"part\"), Transform: ()"),
            ];
            refile(&mut world, body, parts_text(&whole));
            if out.is_some() {
                assert!(log.undo(&mut world).expect("back"));
            }
            // A scene saved before opens as the same world. The other two places are refused as
            // cycles (docs/DEFECTS.md).
            if way == 0 && at < 2 {
                let mut opened = world.emptied();
                opened.load_scene(&was).expect("opens");
                assert_eq!(opened.dump(), world.dump(), "{at}");
            }
            let up = |entity| world.parent(entity).expect("alive");
            assert_eq!([up(arm), up(hand)], [Some(root), Some(arm)], "{at} {way}");
            let link = world.get::<PrefabRoot>(arm).copied();
            assert_eq!(link, linked.then_some(PrefabRoot(post)), "{at} {way}");
            let gave = world.given_by(world.id(arm).expect("alive"), post);
            assert_eq!(world.entity(gave[0]).is_some(), linked, "{at} {way}");
            for part in [arm, hand] {
                assert!(world.get::<Transform>(part).is_some(), "{at} {way}");
            }
            assert_eq!(world.get::<Name>(hand), Some(&Name("own".into())));
            check_saves(&world);
            check_ids(&world);
            check_links(&world);
            if out.is_some() {
                assert!(log.redo(&mut world).expect("out again"));
                assert!(log.undo(&mut world).expect("back again"));
                check_saves(&world);
            }
        }
    }
}

/// An instance that takes in another's root warns of what the world had, not of what the same
/// change spawned under that root. The other instance's file changes with it, and each is refitted.
#[cfg(feature = "dev")]
#[test]
fn an_instance_warns_only_of_what_the_world_had() {
    let (mut world, [_, post]) = prefabs();
    let whole = [(1, None, ""), (5, Some(1), "PrefabRoot: (\"post\")")];
    let body = prefab(&mut world, "body", &whole);
    let root = body.spawn(&mut world, Transform::IDENTITY).expect("made");
    let entity = world.id(root).expect("alive");
    let mut log = Log::default();
    let unlink = Operation::Unlink { entity };
    log.apply(&mut world, unlink).expect("unlinked");
    refile(&mut world, body, parts_text(&whole[..1]));
    assert!(log.undo(&mut world).expect("linked again"));
    let grown = parts_text(&[(1, None, ""), (3, Some(1), ""), (4, Some(3), "")]);
    let texts = [(body, parts_text(&whole)), (post, grown)];
    let refits = world.refits_all(&texts).expect("loads");
    let logged = crate::test_support::logged();
    world.refit_prefab(refits);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["ecs.prefab_took"]);
    for (prefab, text) in texts {
        world.assets_mut().set_prefab_text(prefab, text);
    }
    check_saves(&world);
}

/// Undoing a link leaves a component that code or another author gave the root, though the prefab's
/// file gives one of its type since. It's refused where another author has set one the link gave.
#[cfg(feature = "dev")]
#[test]
fn a_link_undone_leaves_the_components_others_gave_its_root() {
    let own = || Name("own".to_owned());
    for by_code in [true, false] {
        let (mut world, [_, post]) = prefabs();
        let root = world.spawn(Transform::IDENTITY);
        let entity = world.id(root).expect("alive");
        let (mut mine, mut theirs) = (Log::default(), Log::default());
        let link = to_prefab(&world, root, post);
        mine.apply(&mut world, link).expect("linked");
        let add = Operation::Add {
            entity,
            component: "Name".into(),
            value: own().to_value(),
        };
        match by_code {
            true => world.insert(root, own()).expect("alive"),
            false => theirs.apply(&mut world, add).expect("named"),
        }
        let named = parts_text(&[(1, None, "Name: (\"file\")"), (3, Some(1), "")]);
        refile(&mut world, post, named);
        assert!(mine.undo(&mut world).expect("undone"));
        assert_eq!(world.get::<PrefabRoot>(root), None);
        assert_eq!(world.get::<Name>(root), Some(&own()));
        assert_eq!(theirs.undo(&mut world).expect("undone"), !by_code);
    }

    // A component the link gave, which another author has set since.
    let (mut world, [lamp, _]) = prefabs();
    let root = world.spawn(Transform::IDENTITY);
    let entity = world.id(root).expect("alive");
    let (mut mine, mut theirs) = (Log::default(), Log::default());
    let link = to_prefab(&world, root, lamp);
    mine.apply(&mut world, link).expect("linked");
    let set = Operation::Set {
        entity,
        component: "Name".into(),
        path: "0".into(),
        value: Value::String("theirs".into()),
    };
    theirs.apply(&mut world, set).expect("set");
    let error = mine.undo(&mut world).expect_err("theirs since");
    assert_eq!(error.code(), codes::OPS_OVERWRITES, "{error}");
    assert!(theirs.undo(&mut world).expect("undone"));
    assert!(mine.undo(&mut world).expect("undone"));
}

/// Undoing a change of prefab keeps an entity that stayed in the change, though the new prefab's
/// file has taken it in since.
#[cfg(feature = "dev")]
#[test]
fn a_change_of_prefab_undone_keeps_what_the_prefabs_file_took_in() {
    let (mut world, [lamp, post]) = prefabs();
    let root = lamp.spawn(&mut world, Transform::IDENTITY).expect("made");
    let entity = world.id(root).expect("alive");
    let head = world.children(root).expect("alive").next().expect("one");
    let mut mine = Log::default();
    let hat = create_under(&mut world, &mut mine, 0x777, head);
    let before = world.dump();
    let change = to_prefab(&world, root, post);
    let unlink = Operation::Unlink { entity };
    for edit in [change, unlink] {
        mine.apply(&mut world, edit).expect("applied");
    }
    let text = world.save_prefab(root).expect("saved");
    refile(&mut world, post, text.into());
    let link = Operation::Link {
        entity,
        prefab: post,
    };
    mine.apply(&mut world, link).expect("linked");
    let after = world.dump();
    for _ in 0..2 {
        for _ in 0..3 {
            assert!(mine.undo(&mut world).expect("undone"));
        }
        assert_eq!(world.dump(), before);
        assert_eq!(world.parent(hat).ok(), Some(Some(head)));
        for _ in 0..3 {
            assert!(mine.redo(&mut world).expect("redone"));
        }
        assert_eq!(world.dump(), after);
    }
    check_ids(&world);
    check_links(&world);
}
