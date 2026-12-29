//! Prefabs' instances in a world of a context, beside its models and joints.

use gg_core::math::{DVec3, Vec3, Vec4};
use gg_world::WorldInternal;

#[cfg(feature = "dev")]
use std::sync::Arc;

use crate::ecs::*;
use crate::reflect::{Reflect, Value};
use crate::{Context, ModelRoot, Name, Prefab, PrefabRoot, Transform};

#[derive(Clone, Debug, PartialEq, crate::Component)]
struct Lamp {
    color: Vec4,
    bright: f32,
    aim: Option<Entity>,
}

/// A lamp aiming at its bulb, its root turned by a transform instances don't take.
const LAMP: &str = r#"(
    entities: {
        "00000000000000a1": (
            Lamp: (
                color: (1.0, 0.5, 0.0, 1.0),
                bright: 2.0,
                aim: Some("00000000000000b2"),
            ),
            Name: ("lamp"),
            Transform: (
                translation: (5.0, 0.0, 0.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            ),
        ),
        "00000000000000b2": (
            Name: ("bulb"),
            Parent: ("00000000000000a1"),
            Transform: (
                translation: (0.0, 1.0, 0.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            ),
        ),
    },
)
"#;

fn id(n: u64) -> EntityId {
    EntityId::new(n).expect("not zero")
}

/// A post: a root, and under it an instance of [`LAMP`], green, its bulb moved up.
fn post() -> String {
    let bulb = linked(id(0xd4), id(0xb2)).expect("an ID");
    format!(
        r#"(
    entities: {{
        "00000000000000c3": (
            Name: ("post"),
        ),
        "00000000000000d4": (
            Lamp: (
                color: (0.0, 1.0, 0.0, 1.0),
            ),
            Parent: ("00000000000000c3"),
            PrefabRoot: ("lamp.prefab"),
            Transform: (
                translation: (0.0, 2.0, 0.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            ),
        ),
        "{bulb}": (
            Transform: (
                translation: (0.0, 9.0, 0.0),
            ),
        ),
    }},
)
"#
    )
}

/// A context with `Lamp` registered and a prefab per (path, text) of `texts`.
fn with<const N: usize>(texts: [(&str, &str); N]) -> (Context, [Prefab; N]) {
    let mut cx = Context::seeded(1);
    let world = cx.world_mut();
    world.register::<Lamp>().expect("describes itself");
    let assets = world.assets_mut();
    let prefabs =
        texts.map(|(path, text)| assets.add_prefab(path.into(), path.into(), Some(text.into())));
    (cx, prefabs)
}

fn of(world: &World, root: Entity, local: u64) -> Entity {
    let root = world.id(root).expect("alive");
    let mixed = linked(root, id(local)).expect("an ID");
    world.entity(mixed).expect("spawned")
}

fn check_load(world: &World, text: &str) {
    let mut loaded = world.emptied();
    let roots = loaded.load_scene(text).expect("loaded");
    check_ids(&loaded);
    assert_eq!(
        loaded.hash().content,
        world.hash().content,
        "the same world"
    );
    assert_eq!(
        loaded.save_scene(&roots).expect("saved"),
        text,
        "the same bytes"
    );
}

/// Tied to an entity, which can't be none.
#[derive(Clone, Debug, PartialEq, crate::Component)]
struct Tether(Entity);

/// A save refuses a component naming a gone entity where an instance's prefab gives the
/// component.
///
/// A save leaves out a component naming a despawned entity outside an `Option` or a list. It
/// can't leave out one an instance's prefab gives, because the prefab's would load in its
/// place. An entity the instance gives, left differing in nothing else, saves nothing.
#[test]
fn a_save_refuses_a_component_naming_a_gone_entity_that_a_prefab_gives() {
    // A pole tied to its top.
    const POLE: &str = r#"(
    entities: {
        "00000000000000a1": (Tether: ("00000000000000b2")),
        "00000000000000b2": (Parent: ("00000000000000a1")),
    },
)
"#;
    let mut cx = Context::seeded(1);
    let world = cx.world_mut();
    world.register::<Tether>().expect("describes itself");
    let path = || "pole.prefab".into();
    let pole = (world.assets_mut()).add_prefab(path(), path(), Some(POLE.into()));
    let dead = world.spawn(());
    world.despawn(dead).expect("alive");
    let [given, own] = [(); 2].map(|()| pole.spawn(world, Transform::IDENTITY).expect("spawned"));
    world.insert(given, Tether(dead)).expect("alive");
    let error = world.save_scene(&[given]).expect_err("its prefab's");
    assert_eq!(error.code(), "ecs.no_entity", "{error}");
    let top = of(world, own, 0xb2);
    world.insert(top, Tether(dead)).expect("alive");
    let (text, gone) = world.save_scene_noting(&[own]).expect("saved");
    let top = world.id(top).expect("alive");
    assert!(!text.contains(&top.to_string()), "{text}");
    let told: Vec<_> = gone.iter().map(|gone| (gone.entity, gone.to)).collect();
    assert_eq!(told, [(top, dead)]);
}

/// An instance's root takes its prefab root's components, except its own transform.
///
/// The prefab's other entities spawn under it with IDs mixed from the root's. A scene saves
/// each instance as its root, link, transform and other differences, field by field, plus any
/// given entity that differs. It loads to the same world and saves to the same bytes.
#[test]
fn a_scene_saves_what_an_instance_has_otherwise_than_its_prefab() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let world = cx.world_mut();
    let at = Transform {
        translation: DVec3::new(-2.0, 0.0, 0.0),
        ..Transform::IDENTITY
    };
    let first = lamp.spawn(world, at).expect("spawned");
    let second = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    check_ids(world);
    assert_eq!(world.get::<Transform>(first), Some(&at), "its own");
    assert_eq!(world.get::<Name>(first), Some(&Name("lamp".to_owned())));
    assert_eq!(world.get::<PrefabRoot>(first), Some(&PrefabRoot(lamp)));
    let bulb = of(world, first, 0xb2);
    assert_eq!(world.parent(bulb).expect("alive"), Some(first));
    assert_eq!(world.get::<Name>(bulb), Some(&Name("bulb".to_owned())));
    let aim = world.get::<Lamp>(first).expect("the prefab's").aim;
    assert_eq!(aim, Some(bulb), "its own bulb");

    let blue = Value::Vec4(Vec4::new(0.0, 0.0, 1.0, 1.0));
    world
        .set_field(second, "Lamp", "color", &blue)
        .expect("set");
    let other = of(world, second, 0xb2);
    let up = Value::DVec3(DVec3::new(0.0, 3.0, 0.0));
    world
        .set_field(other, "Transform", "translation", &up)
        .expect("set");
    let held = Lamp {
        color: Vec4::ONE,
        bright: 1.0,
        aim: None,
    };
    world.insert(other, held).expect("code may");
    let text = world.save_scene(&[first, second]).expect("saved");
    let [first_id, second_id, other_id] = [first, second, other].map(|e| world.id(e).unwrap());
    // An instance's root at `at`, with `lamp`, what else it changes.
    let root = |id: EntityId, lamp: &str, at: &str| {
        format!(
            r#"        "{id}": (
{lamp}            PrefabRoot: ("lamp.prefab"),
            Transform: (
                translation: {at},
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            ),
        ),
"#
        )
    };
    let blue = r#"            Lamp: (
                color: (0.0, 0.0, 1.0, 1.0),
            ),
"#;
    let held = format!(
        r#"        "{other_id}": (
            Lamp: (
                color: (1.0, 1.0, 1.0, 1.0),
                bright: 1.0,
                aim: None,
            ),
            Transform: (
                translation: (0.0, 3.0, 0.0),
            ),
        ),
"#
    );
    let mut blocks = [
        (first_id, root(first_id, "", "(-2.0, 0.0, 0.0)")),
        (second_id, root(second_id, blue, "(0.0, 0.0, 0.0)")),
        (other_id, held),
    ];
    blocks.sort_by_key(|&(id, _)| id);
    let blocks: String = blocks.into_iter().map(|(_, block)| block).collect();
    assert_eq!(text, format!("(\n    entities: {{\n{blocks}    }},\n)\n"));

    check_load(world, &text);
}

/// A field an instance's entity leaves out takes its prefab's, not its type's default. Saving
/// is refused after code took away a prefab's entity or a component of one.
#[test]
fn what_an_instance_leaves_out_is_its_prefabs() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let text = r#"(
    entities: {
        "0000000000000100": (
            Lamp: (
                bright: 3.0,
            ),
            PrefabRoot: ("lamp.prefab"),
        ),
    },
)
"#;
    let world = cx.world_mut();
    let roots = world.load_scene(text).expect("loaded");
    let bulb = of(world, roots[0], 0xb2);
    let held = world.get::<Lamp>(roots[0]).expect("the prefab's").clone();
    let expected = Lamp {
        color: Vec4::new(1.0, 0.5, 0.0, 1.0),
        bright: 3.0,
        aim: Some(bulb),
    };
    assert_eq!(held, expected);
    assert_eq!(
        world.get::<Transform>(roots[0]),
        None,
        "the prefab's isn't its"
    );
    assert_eq!(world.get::<PrefabRoot>(roots[0]), Some(&PrefabRoot(lamp)));
    assert_eq!(world.save_scene(&roots).expect("saved"), text);
    // A root's own transform doesn't take what it leaves out from the prefab root's either.
    let placed = text
        .replace("0000000000000100", "0000000000000200")
        .replace(
            "            PrefabRoot: (\"lamp.prefab\"),\n",
            "            PrefabRoot: (\"lamp.prefab\"),\n            Transform: (\n                \
             scale: (2.0, 2.0, 2.0),\n            ),\n",
        );
    let other = world.load_scene(&placed).expect("loaded")[0];
    let at = world.get::<Transform>(other).expect("its own");
    assert_eq!(at.translation, DVec3::ZERO, "its default, not the prefab's");
    assert_eq!(at.scale, Vec3::splat(2.0));

    world.remove::<Name>(bulb).expect("code may");
    let error = world.save_scene(&roots).expect_err("its name gone");
    assert_eq!(error.code(), "scene.prefab_missing", "{error:#}");
    world.despawn(bulb).expect("code may");
    let error = world.save_scene(&roots).expect_err("its bulb gone");
    assert_eq!(error.code(), "scene.prefab_missing", "{error:#}");
}

/// An instance inside a prefab spawns under the outer instance, with what the outer prefab
/// gives it.
///
/// Its IDs are mixed again from its own root's. A scene saves only the outer root, plus any
/// differing inner entity under its mixed ID.
#[test]
fn a_prefabs_instances_nest() {
    let post = post();
    let (mut cx, [lamp, post]) = with([("lamp.prefab", LAMP), ("post.prefab", &post)]);
    let world = cx.world_mut();
    let root = post.spawn(world, Transform::IDENTITY).expect("spawned");
    let inner = of(world, root, 0xd4);
    assert_eq!(world.parent(inner).expect("alive"), Some(root));
    assert_eq!(world.get::<PrefabRoot>(inner), Some(&PrefabRoot(lamp)));
    let bulb = of(world, inner, 0xb2);
    let lit = world.get::<Lamp>(inner).expect("the lamp's").clone();
    let expected = Lamp {
        color: Vec4::new(0.0, 1.0, 0.0, 1.0),
        bright: 2.0,
        aim: Some(bulb),
    };
    assert_eq!(lit, expected, "the post's color, the lamp's brightness");
    let place = world
        .get::<Transform>(bulb)
        .expect("the lamp's")
        .translation;
    assert_eq!(place, DVec3::new(0.0, 9.0, 0.0), "where the post moved it");
    let root_id = world.id(root).expect("alive");
    let text = world.save_scene(&[root]).expect("saved");
    let expected = format!(
        "(\n    entities: {{\n        \"{root_id}\": (\n            PrefabRoot: \
             (\"post.prefab\"),\n            Transform: (\n                translation: (0.0, 0.0, \
             0.0),\n                rotation: (0.0, 0.0, 0.0, 1.0),\n                scale: (1.0, \
             1.0, 1.0),\n            ),\n        ),\n    }},\n)\n"
    );
    assert_eq!(text, expected);

    world
        .insert(bulb, Name("globe".to_owned()))
        .expect("code may");
    let text = world.save_scene(&[root]).expect("saved");
    let bulb_id = world.id(bulb).expect("alive");
    assert!(text.contains(&format!(
        "\"{bulb_id}\": (\n            Name: (\"globe\"),\n"
    )));
    check_load(world, &text);
}

/// Overrides are found like a scene save finds them, by the outermost instance giving the
/// entity.
///
/// Named-field structs are compared field by field, other types whole, plus added components.
/// A root's transform is its own. A child of its own under an instance's entity, or an entity
/// of no instance, has no overrides.
#[cfg(feature = "dev")]
#[test]
fn overrides_say_what_an_instances_entities_change() {
    let post = post();
    let (mut cx, [lamp, post]) = with([("lamp.prefab", LAMP), ("post.prefab", &post)]);
    let world = cx.world_mut();
    let root = post.spawn(world, Transform::IDENTITY).expect("spawned");
    let inner = of(world, root, 0xd4);
    let bulb = of(world, inner, 0xb2);
    let none = Overrides {
        root: world.id(root).expect("alive"),
        prefab: post,
        fields: Vec::new(),
        added: Vec::new(),
    };
    let at = Value::DVec3(DVec3::new(4.0, 0.0, 0.0));
    world
        .set_field(root, "Transform", "translation", &at)
        .expect("set");
    for entity in [root, inner, bulb] {
        let found = world.overrides(entity).expect("it loads");
        assert_eq!(
            found,
            Some(none.clone()),
            "the post's changes are its prefab's"
        );
    }
    let bright = Value::F32(5.0);
    world
        .set_field(inner, "Lamp", "bright", &bright)
        .expect("set");
    world
        .insert(bulb, Name("globe".to_owned()))
        .expect("code may");
    let held = Lamp {
        color: Vec4::ONE,
        bright: 1.0,
        aim: None,
    };
    world.insert(bulb, held).expect("code may");
    let changed = |fields: &[(&str, &str)], added: &[&str]| Overrides {
        fields: (fields.iter())
            .map(|&(component, field)| (component.to_owned(), vec![field.to_owned()]))
            .collect(),
        added: added.iter().map(|&added| added.to_owned()).collect(),
        ..none.clone()
    };
    let found = world.overrides(inner).expect("it loads");
    assert_eq!(found, Some(changed(&[("Lamp", "bright")], &[])));
    let found = world.overrides(bulb).expect("it loads");
    assert_eq!(
        found,
        Some(changed(&[("Name", "")], &["Lamp"])),
        "a tuple's whole"
    );

    let alone = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let blue = Value::Vec4(Vec4::new(0.0, 0.0, 1.0, 1.0));
    world.set_field(alone, "Lamp", "color", &blue).expect("set");
    let expected = Overrides {
        root: world.id(alone).expect("alive"),
        prefab: lamp,
        fields: vec![("Lamp".to_owned(), vec!["color".to_owned()])],
        added: Vec::new(),
    };
    assert_eq!(world.overrides(alone).expect("it loads"), Some(expected));
    let child = world.spawn(Transform::IDENTITY);
    world.set_parent(child, Some(bulb)).expect("a child");
    assert_eq!(world.overrides(child).expect("no instance's"), None);
    let plain = world.spawn(Transform::IDENTITY);
    assert_eq!(world.overrides(plain).expect("no instance's"), None);
}

/// A link gives a root its `PrefabRoot` back and spawns nothing, like an unlink's undo.
///
/// The root's subtree holds what its prefab gives, under the IDs its instance mixes. The world
/// is as it was, each entity under its handle. A link is refused for a root already linked,
/// an entity an instance gives, and a subtree that differs from what its prefab gives.
#[test]
fn an_unlinked_instance_links_again_as_it_was() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let root_id = world.id(root).expect("alive");
    let bulb = of(world, root, 0xb2);
    let bulb_id = world.id(bulb).expect("alive");
    let content = world.hash().content;
    let mut log = Log::default();
    let link = Operation::Link {
        entity: root_id,
        prefab: lamp,
    };
    let error = log.apply(world, link.clone()).expect_err("linked already");
    assert_eq!(error.code(), "reflect.has_component", "{error:#}");
    let given = Operation::Link {
        entity: bulb_id,
        prefab: lamp,
    };
    let error = log.apply(world, given).expect_err("the prefab's");
    assert_eq!(error.code(), "ecs.prefab_entity", "{error:#}");
    log.apply(world, Operation::Unlink { entity: root_id })
        .expect("unlinked");
    log.apply(world, link.clone()).expect("linked again");
    assert_eq!(world.hash().content, content, "as it was");
    assert_eq!(world.entity(bulb_id), Some(bulb), "under its handle");
    check_ids(world);
    log.undo(world).expect("unlinked again");
    assert_eq!(world.get::<PrefabRoot>(root), None);
    log.redo(world).expect("linked again");
    assert_eq!(world.hash().content, content);

    log.apply(world, Operation::Unlink { entity: root_id })
        .expect("unlinked");
    let mut refused = |world: &mut World| {
        let error = log.apply(world, link.clone()).expect_err("refused");
        error.code().to_string()
    };
    world.remove::<Name>(bulb).expect("code may");
    assert_eq!(refused(world), "ecs.prefab_missing", "a component gone");
    world
        .insert(bulb, Name("bulb".to_owned()))
        .expect("code may");
    world.set_parent(bulb, None).expect("a root");
    assert_eq!(refused(world), "ecs.prefab_parent");
    world.despawn(bulb).expect("code may");
    assert_eq!(refused(world), "ecs.prefab_missing", "an entity gone");
    assert_eq!(world.get::<PrefabRoot>(root), None, "nothing changed");
}

/// A link redone or an unlink undone is checked like a link, because another author may have
/// changed the subtree.
///
/// It is refused the same way, changing nothing, so a scene still saves. A link is also
/// refused for a given entity that links a prefab its prefab doesn't link it to, like a scene
/// load would refuse it.
#[test]
fn a_link_undone_or_redone_is_checked_as_a_link_is() {
    // A stand and its bulb. Nothing refers to the bulb (a lamp's aim does), so a scene saves
    // without it.
    let stand = "(entities: {\"00000000000000a1\": (Name: (\"stand\")), \"00000000000000b2\": \
                     (Name: (\"bulb\"), Parent: (\"00000000000000a1\"))})\n";
    let dot = "(entities: {\"00000000000000e1\": (Name: (\"dot\"))})\n";
    let (mut cx, [stand, dot]) = with([("stand.prefab", stand), ("dot.prefab", dot)]);
    let world = cx.world_mut();
    let root = stand.spawn(world, Transform::IDENTITY).expect("spawned");
    let root_id = world.id(root).expect("alive");
    let bulb_id = world.id(of(world, root, 0xb2)).expect("alive");
    let (mut mine, mut theirs) = (Log::default(), Log::default());
    let link = Operation::Link {
        entity: root_id,
        prefab: stand,
    };
    let unlink = Operation::Unlink { entity: root_id };
    let delete = Operation::Delete { entity: bulb_id };
    mine.apply(world, unlink.clone()).expect("unlinked");
    mine.apply(world, link.clone()).expect("linked");
    mine.undo(world).expect("unlinked again");
    theirs
        .apply(world, delete.clone())
        .expect("an entity of its own");
    let error = mine.redo(world).expect_err("its bulb gone");
    assert_eq!(error.code(), "ecs.prefab_missing", "{error:#}");
    assert_eq!(world.get::<PrefabRoot>(root), None, "nothing changed");
    world.save_scene(&[root]).expect("it saves");

    theirs.undo(world).expect("the bulb back");
    mine.apply(world, link.clone()).expect("linked again");
    mine.apply(world, unlink).expect("unlinked");
    theirs.apply(world, delete).expect("an entity of its own");
    let error = mine.undo(world).expect_err("its bulb gone");
    assert_eq!(error.code(), "ecs.prefab_missing", "{error:#}");
    assert_eq!(world.get::<PrefabRoot>(root), None, "nothing changed");
    world.save_scene(&[root]).expect("it saves");

    theirs.undo(world).expect("the bulb back");
    let add = Operation::Add {
        entity: bulb_id,
        component: "PrefabRoot".into(),
        value: PrefabRoot(dot).to_value(),
    };
    theirs.apply(world, add).expect("an entity of its own");
    let error = mine.apply(world, link).expect_err("its bulb linked");
    assert_eq!(error.code(), "ecs.prefab_entity", "{error:#}");
    assert_eq!(world.get::<PrefabRoot>(root), None, "nothing changed");
}

/// A subtree saved as a prefab gives each entity the local ID that the instance rooted at the
/// subtree mixes to its ID.
///
/// - A nested instance's entities get IDs mixed from its root's. The root is at its origin.
/// - Linked, it's an instance holding every entity under its ID, model nodes too, with no
///   differences. A scene saves it as only the link and transform. Undone, it's as it was.
/// - Refused: an instance's entity or root, a model's node, and a subtree that refers outside
///   itself.
#[cfg(feature = "dev")]
#[test]
fn a_subtree_saved_as_a_prefab_links_under_its_ids() {
    let (mut cx, [_lamp]) = with([("lamp.prefab", LAMP)]);
    crate::model::tests::added(&mut cx, "m", crate::model::tests::imported());
    let world = cx.world_mut();
    let globe = linked(id(0x40), id(0xb2)).expect("an ID");
    let transform = |x: f32| {
        format!(
            "Transform: (translation: ({x:?}, 0.0, 0.0), rotation: (0.0, 0.0, 0.0, 1.0), \
                 scale: (1.0, 1.0, 1.0))"
        )
    };
    let text = format!(
        "(entities: {{\"0000000000000010\": (Name: (\"stand\"), {}), \
             \"0000000000000020\": (Lamp: (color: (1.0, 1.0, 1.0, 1.0), bright: 1.0, aim: \
             Some(\"0000000000000030\")), Parent: (\"0000000000000010\")), \
             \"0000000000000030\": (Name: (\"b\"), Parent: (\"0000000000000020\")), \
             \"0000000000000040\": (Parent: (\"0000000000000010\"), PrefabRoot: (\"lamp.prefab\"), \
             {}), \"{globe}\": (Name: (\"globe\")), \
             \"0000000000000050\": (ModelRoot: (\"m\"), Parent: (\"0000000000000010\"))}})\n",
        transform(3.0),
        transform(2.0)
    );
    let roots = world.load_scene(&text).expect("loaded");
    let root = roots[0];
    let root_id = id(0x10);
    let node = world.children(world.entity(id(0x50)).expect("alive"));
    let node = node.expect("alive").next().expect("a node");
    let node_id = world.id(node).expect("alive");
    let before = world.save_scene(&roots).expect("saved");
    let content = world.hash().content;
    let saved = world.save_prefab(root).expect("saved as a prefab");
    let own = [0x10, 0x20, 0x30, 0x40, 0x50].map(|n| unlinked(root_id, id(n)).expect("an ID"));
    let mut locals = own.to_vec();
    locals.push(linked(own[3], id(0xb2)).expect("an ID"));
    locals.sort();
    assert_eq!(World::scene_ids(&saved).expect("its IDs"), locals);
    assert!(saved.contains("translation: (0.0, 0.0, 0.0)"), "{saved}");
    assert!(!saved.contains("ModelNode"), "{saved}");
    let stand = world.assets_mut().add_prefab(
        "stand.prefab".into(),
        "stand.prefab".into(),
        Some(saved.into()),
    );

    let mut log = Log::default();
    let link = Operation::Link {
        entity: root_id,
        prefab: stand,
    };
    log.apply(world, link).expect("linked");
    let ids = [0x10, 0x20, 0x30, 0x40, 0x50].map(id);
    for held in ids.into_iter().chain([globe, node_id]) {
        assert!(world.entity(held).is_some(), "{held} kept");
    }
    check_ids(world);
    for held in ids.into_iter().chain([globe]) {
        let found = world.overrides(world.entity(held).expect("alive"));
        let found = found.expect("it loads").expect("an instance's");
        assert_eq!((found.root, found.prefab), (root_id, stand), "{held}");
        assert!(
            found.fields.is_empty() && found.added.is_empty(),
            "{held}: {found:?}"
        );
    }
    let instance = world.save_scene(&roots).expect("saved");
    let expected = "(\n    entities: {\n        \"0000000000000010\": (\n            \
                        PrefabRoot: (\"stand.prefab\"),\n            Transform: (\n                \
                        translation: (3.0, 0.0, 0.0),\n                rotation: (0.0, 0.0, 0.0, \
                        1.0),\n                scale: (1.0, 1.0, 1.0),\n            ),\n        \
                        ),\n    },\n)\n";
    assert_eq!(instance, expected);
    check_load(world, &instance);
    log.undo(world).expect("unlinked");
    assert_eq!(world.save_scene(&roots).expect("saved"), before);
    assert_eq!(world.hash().content, content, "as it was");
    log.redo(world).expect("linked again");
    assert_eq!(world.save_scene(&roots).expect("saved"), instance);

    // Its undo is an unlink, so what the file has given since stays, as the root's own.
    let text = world
        .assets()
        .prefab_text(stand)
        .expect("saved")
        .to_string();
    let shade = format!("\"00000000000000c7\": (Parent: (\"{}\")),", own[0]);
    refit(
        world,
        stand,
        text.replacen("entities: {", &format!("entities: {{{shade}"), 1)
            .into(),
    );
    let shade = linked(root_id, id(0xc7)).expect("an ID");
    log.undo(world).expect("unlinked");
    let unlinked = world.save_scene(&roots).expect("saved");
    assert!(unlinked.contains(&format!("\"{shade}\"")), "{unlinked}");
    check_load(world, &unlinked);
    log.redo(world).expect("linked again");
    assert_eq!(world.save_scene(&roots).expect("saved"), instance);

    let refused = |world: &World, held: Entity| {
        let error = world.save_prefab(held).expect_err("refused");
        error.code().to_string()
    };
    assert_eq!(refused(world, root), "scene.prefab_variant");
    let given = world.entity(id(0x20)).expect("alive");
    assert_eq!(refused(world, given), "ecs.prefab_entity");
    let node = world.entity(node_id).expect("alive");
    assert_eq!(refused(world, node), "ecs.model_node");
    let outside = world.spawn(Transform::IDENTITY);
    let aimed = world.spawn(Lamp {
        color: Vec4::ONE,
        bright: 1.0,
        aim: Some(outside),
    });
    assert_eq!(refused(world, aimed), "scene.outside");
}

/// A model root in a prefab spawns its nodes in each instance, with IDs mixed from the
/// instance entity's. A scene saves the instance without them.
#[test]
fn a_model_in_a_prefab_spawns_its_nodes_in_each_instance() {
    let text = "(\n    entities: {\n        \"00000000000000e1\": (),\n        \
                    \"00000000000000f2\": (\n            ModelRoot: (\"m\"),\n            \
                    Parent: (\"00000000000000e1\"),\n        ),\n    },\n)\n";
    let (mut cx, [statue]) = with([("statue.prefab", text)]);
    let (model, _) = crate::model::tests::added(&mut cx, "m", crate::model::tests::imported());
    let world = cx.world_mut();
    let root = statue.spawn(world, Transform::IDENTITY).expect("spawned");
    let held = of(world, root, 0xf2);
    assert_eq!(world.get::<ModelRoot>(held), Some(&ModelRoot(model)));
    let held_id = world.id(held).expect("alive");
    let nodes: Vec<Entity> = world.children(held).expect("alive").collect();
    assert_eq!(nodes.len(), 2, "the model's two top nodes");
    let first = crate::ecs::node_id(held_id, 0).expect("an ID");
    assert_eq!(world.id(nodes[0]), Some(first));
    let saved = world.save_scene(&[root]).expect("saved");
    assert!(!saved.contains("ModelNode"), "{saved}");
    check_load(world, &saved);
}

/// A prefab that links itself, through others or not, is refused. So is one whose root links
/// another.
#[test]
fn a_prefab_that_links_itself_or_whose_root_links_one_is_refused() {
    // A prefab of a root and a child of it linking prefab `of`.
    let link = |root: u64, child: u64, of: &str| {
        format!(
            r#"(
    entities: {{
        "{root:016x}": (),
        "{child:016x}": (
            Parent: ("{root:016x}"),
            PrefabRoot: ("{of}"),
        ),
    }},
)
"#
        )
    };
    let [a, b, c] = [
        link(1, 2, "b.prefab"),
        link(3, 4, "a.prefab"),
        link(5, 6, "c.prefab"),
    ];
    let variant = r#"(
    entities: {
        "0000000000000007": (
            PrefabRoot: ("lamp.prefab"),
        ),
    },
)
"#;
    let (mut cx, [a, _, c, variant, _]) = with([
        ("a.prefab", &a),
        ("b.prefab", &b),
        ("c.prefab", &c),
        ("variant.prefab", variant),
        ("lamp.prefab", LAMP),
    ]);
    let world = cx.world_mut();
    let count = |world: &World| world.entities(None).map_or(0, |entities| entities.len());
    let before = count(world);
    for (prefab, code) in [
        (a, "scene.prefab_cycle"),
        (c, "scene.prefab_cycle"),
        (variant, "scene.prefab_variant"),
    ] {
        let error = prefab.spawn(world, Transform::IDENTITY).expect_err(code);
        assert_eq!(error.code(), code, "{error:#}");
    }
    let error = (world.load_scene(
        "(\n    entities: {\n        \"0000000000000100\": (\n            PrefabRoot: \
             (\"a.prefab\"),\n        ),\n    },\n)\n",
    ))
    .expect_err("a cycle");
    assert_eq!(error.code(), "scene.prefab_cycle", "{error:#}");
    assert!(
        error.to_string().contains("in prefab `a.prefab`"),
        "{error:#}"
    );
    assert_eq!(count(world), before, "nothing spawned");
}

/// Tools edit an instance, but can't remove its prefab's entities or components.
///
/// - They create an instance, as one edit with its entities.
/// - They change and revert its entities' fields.
/// - They change its prefab or remove it. Undo restores entities and fields.
/// - They unlink it into entities of its own.
/// - They copy it with IDs mixed from the copy's.
#[test]
fn tools_change_an_instance_and_take_none_of_its_prefab_away() {
    let post = post();
    let (mut cx, [lamp, post]) = with([("lamp.prefab", LAMP), ("post.prefab", &post)]);
    let world = cx.world_mut();
    let mut log = Log::default();
    let create = Operation::Create {
        entity: None,
        parent: None,
        components: vec![
            ("PrefabRoot".into(), PrefabRoot(lamp).to_value()),
            ("Transform".into(), Transform::IDENTITY.to_value()),
        ],
    };
    log.apply(world, create).expect("made");
    let Some(
        [
            Operation::Create {
                entity: Some(root_id),
                ..
            },
        ],
    ) = log.undoable()
    else {
        panic!("a create");
    };
    let root_id = *root_id;
    let root = world.entity(root_id).expect("made");
    let bulb = of(world, root, 0xb2);
    let bulb_id = world.id(bulb).expect("alive");
    assert_eq!(world.get::<Name>(root), Some(&Name("lamp".to_owned())));
    check_ids(world);

    let refused = [
        Operation::Delete { entity: bulb_id },
        Operation::Reparent {
            entity: bulb_id,
            parent: None,
        },
        Operation::Remove {
            entity: bulb_id,
            component: "Name".into(),
        },
        Operation::Remove {
            entity: root_id,
            component: "Lamp".into(),
        },
        Operation::Unlink { entity: bulb_id },
        Operation::Add {
            entity: bulb_id,
            component: "PrefabRoot".into(),
            value: PrefabRoot(lamp).to_value(),
        },
    ];
    for operation in refused {
        let said = operation.to_string();
        let error = log.apply(world, operation).expect_err(&said);
        assert_eq!(error.code(), "ecs.prefab_entity", "{said}: {error:#}");
    }
    let error = log.apply(
        world,
        Operation::Revert {
            entity: root_id,
            component: "Transform".into(),
            path: String::new(),
        },
    );
    assert_eq!(error.expect_err("its own").code(), "ecs.no_prefab");

    // A component of its own on the prefab's entity goes freely.
    let held = Operation::Add {
        entity: bulb_id,
        component: "Lamp".into(),
        value: Lamp {
            color: Vec4::ONE,
            bright: 1.0,
            aim: None,
        }
        .to_value(),
    };
    log.apply(world, held).expect("added");
    let remove = Operation::Remove {
        entity: bulb_id,
        component: "Lamp".into(),
    };
    log.apply(world, remove).expect("its own");
    log.undo(world).expect("given back");

    // A field set, and set back to the prefab's.
    let up = Value::DVec3(DVec3::new(0.0, 5.0, 0.0));
    let place = |world: &World| world.get::<Transform>(bulb).expect("alive").translation;
    let set = Operation::Set {
        entity: bulb_id,
        component: "Transform".into(),
        path: "translation".to_owned(),
        value: up,
    };
    log.apply(world, set).expect("set");
    let revert = Operation::Revert {
        entity: bulb_id,
        component: "Transform".into(),
        path: "translation".to_owned(),
    };
    log.apply(world, revert).expect("reverted");
    assert_eq!(place(world), DVec3::new(0.0, 1.0, 0.0), "the prefab's");
    log.undo(world).expect("undone");
    assert_eq!(place(world), DVec3::new(0.0, 5.0, 0.0));

    // Another prefab, and back. Its entities and fields are as they were.
    let content = world.hash().content;
    let relink = Operation::Set {
        entity: root_id,
        component: "PrefabRoot".into(),
        path: "0".to_owned(),
        value: Value::Prefab(post),
    };
    log.apply(world, relink).expect("relinked");
    assert_eq!(world.entity(bulb_id), None, "the lamp's bulb gone");
    assert_eq!(world.get::<Name>(root), Some(&Name("post".to_owned())));
    assert_eq!(world.get::<Lamp>(root), None, "the lamp's root's");
    let inner = of(world, root, 0xd4);
    assert_eq!(world.get::<PrefabRoot>(inner), Some(&PrefabRoot(lamp)));
    check_ids(world);
    log.undo(world).expect("undone");
    assert_eq!(world.hash().content, content, "as it was");
    assert_eq!(world.entity(bulb_id), Some(bulb), "under its handle");
    log.redo(world).expect("redone");
    assert_eq!(world.entity(bulb_id), None);
    log.undo(world).expect("undone again");

    // Taken away, with its entities and its root's components.
    let remove = Operation::Remove {
        entity: root_id,
        component: "PrefabRoot".into(),
    };
    log.apply(world, remove).expect("taken away");
    assert_eq!(world.entity(bulb_id), None);
    assert_eq!(world.get::<Lamp>(root), None);
    assert_eq!(
        world.get::<Transform>(root),
        Some(&Transform::IDENTITY),
        "its own"
    );
    log.undo(world).expect("given back");
    assert_eq!(world.hash().content, content);

    // Unlinked, its entities are its own and go freely. The undo links again.
    log.apply(world, Operation::Unlink { entity: root_id })
        .expect("unlinked");
    assert_eq!(world.get::<PrefabRoot>(root), None);
    assert_eq!(world.entity(bulb_id), Some(bulb), "kept");
    log.apply(world, Operation::Delete { entity: bulb_id })
        .expect("its own");
    log.undo(world).expect("back");
    log.undo(world).expect("linked again");
    assert_eq!(world.hash().content, content);
    let error = log.apply(world, Operation::Delete { entity: bulb_id });
    assert_eq!(error.expect_err("the prefab's").code(), "ecs.prefab_entity");

    // A copy. Its bulb's ID mixes from the copy's, and its field is kept.
    let duplicate = Operation::Duplicate {
        entity: root_id,
        copies: Vec::new(),
    };
    log.apply(world, duplicate).expect("copied");
    let Some([Operation::Duplicate { copies, .. }]) = log.undoable() else {
        panic!("a duplicate");
    };
    let copies = copies.clone();
    let copy = world.entity(copies[0]).expect("copied");
    assert_eq!(copies.len(), 1, "the root alone: {copies:?}");
    let copied = of(world, copy, 0xb2);
    let at = world.get::<Transform>(copied).expect("alive").translation;
    assert_eq!(at, DVec3::new(0.0, 5.0, 0.0));
    log.undo(world).expect("uncopied");
    assert_eq!(world.entity(copies[0]), None);
    check_ids(world);

    // Unmade whole, and made again under its IDs.
    while log.undo(world).expect("undone") {}
    assert_eq!(world.entity(root_id), None);
    assert_eq!(world.entity(bulb_id), None);
    log.redo(world).expect("made again");
    assert_eq!(
        world.entity(bulb_id).map(|bulb| world.id(bulb)),
        Some(Some(bulb_id))
    );
    check_ids(world);
}

/// A world with instances saves whole as a snapshot file, which loads to the same world.
#[test]
fn a_snapshot_file_keeps_instances() {
    let post = post();
    let (mut cx, [_, post]) = with([("lamp.prefab", LAMP), ("post.prefab", &post)]);
    let world = cx.world_mut();
    let root = post.spawn(world, Transform::IDENTITY).expect("spawned");
    let bulb = of(world, of(world, root, 0xd4), 0xb2);
    world
        .insert(bulb, Name("globe".to_owned()))
        .expect("code may");
    let mut text = String::new();
    world.save_whole(&mut text).expect("saved");
    let mut loaded = world.scratch();
    let lines = text.lines().enumerate().map(|(at, line)| (at + 1, line));
    loaded.load_whole(lines, true).expect("loaded");
    assert_eq!(loaded.hash(), world.hash());
    let root_id = world.id(root).expect("alive");
    let restored = loaded.entity(root_id).expect("loaded");
    assert_eq!(
        loaded.save_scene(&[restored]).expect("saved after loading"),
        world.save_scene(&[root]).expect("saved before loading")
    );
}

#[cfg(feature = "dev")]
fn with_child(text: &str, local: u64, name: &str) -> Arc<str> {
    text.replace(
        "    },\n)\n",
        &format!(
            "        \"{local:016x}\": (Name: (\"{name}\"), Parent: (\"00000000000000a1\")),\n    }},\n)\n"
        ),
    )
    .into()
}

#[cfg(feature = "dev")]
fn refit(world: &mut World, prefab: Prefab, text: Arc<str>) {
    world.refit_prefab(world.refits(prefab, &text).expect("loads"));
    world.assets_mut().set_prefab_text(prefab, text);
}

/// As its prefab's file changes, an instance takes each field still as the prefab had it.
///
/// It keeps the rest. Newly given entities spawn under their IDs, and dropped ones go. A text
/// that doesn't load changes nothing.
#[cfg(feature = "dev")]
#[test]
fn instances_take_what_their_prefab_changes_and_keep_the_rest() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let blue = Value::Vec4(Vec4::new(0.0, 0.0, 1.0, 1.0));
    world.set_field(root, "Lamp", "color", &blue).expect("set");
    let bulb = of(world, root, 0xb2);
    let other = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let other_bulb = of(world, other, 0xb2);
    let changed = LAMP
        .replace("color: (1.0, 0.5, 0.0, 1.0)", "color: (0.2, 0.2, 0.2, 1.0)")
        .replace("bright: 2.0", "bright: 4.0")
        .replace("(\"bulb\")", "(\"globe\")");
    refit(world, lamp, with_child(&changed, 0xc5, "shade"));
    for (instance, target, color) in [
        (root, bulb, Vec4::new(0.0, 0.0, 1.0, 1.0)),
        (other, other_bulb, Vec4::new(0.2, 0.2, 0.2, 1.0)),
    ] {
        let expected = Lamp {
            color,
            bright: 4.0,
            aim: Some(target),
        };
        assert_eq!(world.get::<Lamp>(instance), Some(&expected));
        assert_eq!(world.get::<Name>(target), Some(&Name("globe".to_owned())));
        let shade = of(world, instance, 0xc5);
        assert_eq!(world.parent(shade).expect("alive"), Some(instance));
    }
    check_ids(world);

    // Only the instance that changed its name keeps it when the prefab drops the component.
    let own = Name("mine".into());
    world.insert(root, own.clone()).expect("renamed");
    let bulbless: Arc<str> = r#"(
    entities: {
        "00000000000000a1": (
            Lamp: (
                color: (0.2, 0.2, 0.2, 1.0),
                bright: 4.0,
                aim: None,
            ),
        ),
        "00000000000000c5": (
            Name: ("shade"),
            Parent: ("00000000000000a1"),
        ),
    },
)
"#
    .into();
    refit(world, lamp, bulbless);
    assert_eq!(world.get::<Name>(root), Some(&own));
    assert_eq!(world.get::<Name>(other), None);
    for (instance, target) in [(root, bulb), (other, other_bulb)] {
        assert!(!world.contains(target), "gone with the prefab's");
        assert_eq!(world.get::<Lamp>(instance).expect("kept").aim, None);
    }
    check_ids(world);

    let hash = world.hash();
    let cycle: Arc<str> = r#"(
    entities: {
        "0000000000000001": (),
        "0000000000000002": (
            Parent: ("0000000000000001"),
            PrefabRoot: ("lamp.prefab"),
        ),
    },
)
"#
    .into();
    let error = world.refits(lamp, &cycle).err().expect("a cycle");
    assert_eq!(error.code(), "scene.prefab_cycle", "{error:#}");
    assert_eq!(world.hash(), hash, "nothing changed");
    // A save needs the text last taken, as from a build that had a type of it, to load.
    let gone = changed.replace("Lamp: (", "Torch: (");
    (world.assets_mut()).set_prefab_text(lamp, gone.into());
    let error = world.save_scene(&[root]).expect_err("no such type");
    assert_eq!(error.code(), "reflect.unknown_type", "{error:#}");
    let says = "a prefab's text as last taken doesn't load: in prefab `lamp.prefab`, ";
    assert!(error.to_string().contains(says), "{error}");
}

/// Tiles drawn on a prefab's generated map reach the instances nobody drew on, which a save then
/// leaves to the prefab. A dug instance keeps its own. It's the same for tiles written in the
/// prefab's file by hand, which lacks the digests the engine writes beside tiles it made.
#[cfg(feature = "dev")]
#[test]
fn a_map_drawn_on_in_its_prefab_reaches_the_undrawn_instances() {
    use crate::{TileGen, TileMap};

    let mut drawing = Context::seeded(2);
    let world = drawing.world_mut();
    let generator = TileGen {
        width: 12,
        height: 8,
        surface: 3,
        ..TileGen::default()
    };
    let root = world.spawn((Transform::IDENTITY, TileMap::default(), generator));
    let made = world.save_scene(&[root]).expect("saved");
    crate::tile_gen::fill(world);
    let draw = |world: &mut World, root, column, symbol| {
        let map = world.get_mut::<TileMap>(root).expect("a map");
        assert!(map.set(column, 6, symbol));
        map.tiles.clone()
    };
    let drawn = draw(world, root, 2, '!');
    let text = world.save_scene(&[root]).expect("saved");

    let (mut cx, [prefab]) = with([("map.prefab", &made)]);
    let world = cx.world_mut();
    let spawned = [0; 2].map(|_| prefab.spawn(world, Transform::IDENTITY).expect("spawned"));
    crate::tile_gen::fill(world);
    let [undrawn, dug] = spawned;
    let own = draw(world, dug, 4, '?');
    let changed = world.overrides(undrawn).expect("loads").expect("a root");
    assert_eq!(changed.fields, [], "as the prefab makes it");
    let by_hand: String = (text.split_inclusive('\n'))
        .filter(|line| !line.trim_start().starts_with("made"))
        .collect();
    assert_ne!(by_hand, text);
    let named = |component: &str, fields: &[&str]| {
        let fields = fields.iter().map(|&field| field.to_owned()).collect();
        (component.to_owned(), fields)
    };
    // The dug one's own digests say that its tiles were dug, so its load doesn't take its generator
    // for a new one.
    let digests = vec![
        named("TileMap", &["tiles", "made_tiles"]),
        named("TileGen", &["made"]),
    ];
    let tiles = vec![named("TileMap", &["tiles"])];
    let logged = crate::testing::logged();
    let warned = || {
        let codes = logged.codes.try_iter();
        codes.filter(|code| code == "tile_gen.kept").count()
    };
    // The tiles of `root` as a scene that saves it loads.
    let loaded = |world: &World, root| {
        let text = world.save_scene(&[root]).expect("saved");
        let mut loaded = world.emptied();
        let root = loaded.load_scene(&text).expect("loaded")[0];
        crate::tile_gen::fill(&mut loaded);
        loaded.get::<TileMap>(root).expect("a map").tiles.clone()
    };
    for (text, digs) in [(by_hand, digests), (text.clone(), tiles)] {
        refit(world, prefab, text.into());
        crate::tile_gen::fill(world);
        let tiles = spawned.map(|root| world.get::<TileMap>(root).expect("a map").tiles.clone());
        assert_eq!(tiles, [drawn.clone(), own.clone()]);
        let changed = world.overrides(undrawn).expect("loads").expect("a root");
        assert_eq!(changed.fields, [], "as the prefab gives it");
        let text = world.save_scene(&[undrawn]).expect("saved");
        assert!(
            !text.contains("TileMap") && !text.contains("TileGen"),
            "{text}"
        );
        let changed = world.overrides(dug).expect("loads").expect("a root");
        assert_eq!(changed.fields, digs);
        assert_eq!(loaded(world, undrawn), drawn);
        assert_eq!(loaded(world, dug), own);
        assert_eq!(warned(), 0);
        // Another seed warns as it comes, and no load of it does.
        let seeded = prefab.spawn(world, Transform::IDENTITY).expect("spawned");
        crate::tile_gen::fill(world);
        assert_eq!(warned(), 0);
        world.get_mut::<TileGen>(seeded).expect("one").seed = 9;
        crate::tile_gen::fill(world);
        assert_eq!(warned(), 1);
        assert_eq!((loaded(world, seeded), warned()), (drawn.clone(), 0));
        world.despawn(seeded).expect("alive");
    }
    // So does a seed changed by hand in the prefab's file.
    refit(world, prefab, text.replace("seed: 0,", "seed: 5,").into());
    crate::tile_gen::fill(world);
    assert_eq!(world.get::<TileGen>(undrawn).expect("one").seed, 5);
    assert!(warned() > 0);
    assert_eq!((loaded(world, undrawn), warned()), (drawn, 0));
}

/// An entity whose prefab's file now puts it under an entity code moved under it stays where it is,
/// and the refit warns `ecs.parent_cycle`. If its parent goes, it moves up.
#[cfg(feature = "dev")]
#[test]
fn a_refit_that_would_make_a_cycle_warns_and_leaves_the_entity() {
    let shaded = with_child(LAMP, 0xc5, "shade");
    let (mut cx, [lamp]) = with([("lamp.prefab", &shaded)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let (bulb, shade) = (of(world, root, 0xb2), of(world, root, 0xc5));
    world.set_parent(shade, Some(bulb)).expect("code may");
    // The bulb's parent, which comes before the shade's, is the shade's now.
    let swapped: Arc<str> = shaded
        .replacen(
            "Parent: (\"00000000000000a1\")",
            "Parent: (\"00000000000000c5\")",
            1,
        )
        .into();
    let logged = crate::testing::logged();
    refit(world, lamp, swapped);
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["ecs.parent_cycle"]);
    assert_eq!(world.parent(bulb).expect("alive"), Some(root));
    assert_eq!(world.parent(shade).expect("alive"), Some(bulb));

    let chain = bare(&[(1, None), (2, Some(1)), (3, Some(2)), (4, Some(1))]);
    let (mut cx, [prefab]) = with([("chain.prefab", &chain)]);
    let world = cx.world_mut();
    let root = prefab.spawn(world, Transform::IDENTITY).expect("spawned");
    let (third, fourth) = (of(world, root, 3), of(world, root, 4));
    world.set_parent(fourth, Some(third)).expect("code may");
    refit(
        world,
        prefab,
        bare(&[(1, None), (3, Some(4)), (4, Some(1))]),
    );
    let codes: Vec<String> = logged.codes.try_iter().collect();
    assert_eq!(codes, ["ecs.parent_cycle", "ecs.prefab_left"]);
    assert_eq!(world.parent(third).ok(), Some(Some(root)));
    assert_eq!(world.parent(fourth).ok(), Some(Some(third)));
}

/// A scene edit changing an instance's entity sets its field.
///
/// A scene edit adding an instance first makes the root with its link and its prefab's
/// entities, then the rest.
#[cfg(feature = "dev")]
#[test]
fn a_scene_edit_links_an_instance_before_the_rest() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let old = world.save_scene(&[root]).expect("saved");
    let mut edited = world.clone();
    let bulb = of(&edited, root, 0xb2);
    let up = Value::DVec3(DVec3::new(0.0, 7.0, 0.0));
    edited
        .set_field(bulb, "Transform", "translation", &up)
        .expect("set");
    let other = lamp
        .spawn(&mut edited, Transform::IDENTITY)
        .expect("spawned");
    let new = edited.save_scene(&[root, other]).expect("saved");
    let crate::ecs::SceneEdit::Creates(creates) =
        world.scene_edit(Some(&old), &new).expect("an edit")
    else {
        panic!("the other's root first");
    };
    let other_id = edited.id(other).expect("alive");
    assert!(
        matches!(&creates[..], [Operation::Create { entity: Some(made), components, .. }]
            if *made == other_id && components[0].0 == "PrefabRoot"),
        "{creates:?}"
    );
    let mut log = Log::default();
    log.apply_all(world, creates).expect("made");
    let crate::ecs::SceneEdit::Changes(rest) = world.scene_edit(Some(&old), &new).expect("an edit")
    else {
        panic!("the rest");
    };
    log.apply_all(world, rest).expect("applied");
    assert_eq!(world.hash().content, edited.hash().content);
}

/// An unlink keeps the instance's entities. Relinking remakes them under the same IDs.
///
/// A delete clears joint fields naming the bulb (`Component::cleared`). They must follow the
/// remade bulb, then the original on undo.
#[cfg(feature = "dev")]
#[test]
fn a_scene_edit_unlinks_an_instance_and_links_it_again() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let root_id = world.id(root).expect("alive");
    let bulb = of(world, root, 0xb2);
    let joint = |a, b| crate::Joint3D {
        body_a: Some(a),
        body_b: Some(b),
        ..crate::Joint3D::default()
    };
    let first = world.spawn(joint(root, bulb));
    let second = world.spawn(joint(bulb, root));
    let roots = [root, first, second];
    let linked_text = world.save_scene(&roots).expect("saved");
    let content = world.hash().content;
    let mut unlinked = world.clone();
    let unlink = Operation::Unlink { entity: root_id };
    Log::default()
        .apply(&mut unlinked, unlink)
        .expect("unlinked");
    let unlinked_text = unlinked.save_scene(&roots).expect("saved");
    // The edit from `old` to `new`, with creates first, then the rest.
    let edit = |world: &mut World, log: &mut Log, old: &str, new: &str| {
        let crate::ecs::SceneEdit::Creates(creates) =
            world.scene_edit(Some(old), new).expect("an edit")
        else {
            panic!("the link first");
        };
        log.apply_all(world, creates).expect("linked");
        let crate::ecs::SceneEdit::Changes(rest) =
            world.scene_edit(Some(old), new).expect("an edit")
        else {
            panic!("the rest");
        };
        log.apply_all(world, rest).expect("applied");
    };
    let check = |world: &World, held: Entity, text: &str| {
        assert_eq!(of(world, root, 0xb2), held);
        assert_eq!(world.get::<crate::Joint3D>(first), Some(&joint(root, held)));
        assert_eq!(
            world.get::<crate::Joint3D>(second),
            Some(&joint(held, root))
        );
        assert_eq!(world.save_scene(&roots).expect("saved"), text);
        check_ids(world);
    };
    let mut log = Log::default();
    edit(world, &mut log, &linked_text, &unlinked_text);
    assert_eq!(world.get::<PrefabRoot>(root), None);
    assert_eq!(world.get::<Name>(root), Some(&Name("lamp".to_owned())));
    assert_eq!(world.hash().content, unlinked.hash().content);
    check(world, bulb, &unlinked_text);

    edit(world, &mut log, &unlinked_text, &linked_text);
    let remade = of(world, root, 0xb2);
    assert_ne!(remade, bulb, "made again");
    assert_eq!(world.get::<PrefabRoot>(root), Some(&PrefabRoot(lamp)));
    assert_eq!(world.hash().content, content);
    check(world, remade, &linked_text);

    assert!(log.undo(world).expect("fields undone"));
    assert!(log.undo(world).expect("link undone"));
    check(world, bulb, &unlinked_text);
    assert!(log.redo(world).expect("link redone"));
    assert!(log.redo(world).expect("fields redone"));
    check(world, remade, &linked_text);
    log.clear(world);
    check_ids(world);
}

/// A saved file puts an entity under a part of a prefab that goes with an entity the file drops,
/// because the game moved the part there. The entity goes to the nearest above that stays.
#[cfg(feature = "dev")]
#[test]
fn what_a_file_puts_under_a_part_that_goes_stays() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let bulb = of(world, root, 0xb2);
    let [shade, dropped] = [(); 2].map(|()| world.spawn(Transform::IDENTITY));
    let old = world.save_scene(&[root, shade, dropped]).expect("saved");
    let mut file = world.clone();
    file.set_parent(shade, Some(bulb)).expect("no cycle");
    let new = file.save_scene(&[root]).expect("saved");
    world.set_parent(bulb, Some(dropped)).expect("no cycle");
    let before = world.hash().content;
    let SceneEdit::Changes(changes) = world.scene_edit(Some(&old), &new).expect("an edit") else {
        panic!("nothing to make");
    };
    let mut log = Log::default();
    log.apply_all(world, changes).expect("applied");
    assert!(!world.contains(dropped) && !world.contains(bulb));
    assert_eq!(world.parent(shade).expect("the file holds it"), Some(root));
    assert!(log.undo(world).expect("undone"));
    assert_eq!(world.hash().content, before);
}

/// A gesture's sets of an instance's link are one edit, each of which it keeps.
///
/// Its undo restores the prefab before it, with its entities under their handles.
#[test]
fn a_gestures_sets_of_an_instances_link_undo_whole() {
    let post = post();
    let globe = LAMP.replace("(\"bulb\")", "(\"globe\")");
    let (mut cx, [lamp, post, globe]) = with([
        ("lamp.prefab", LAMP),
        ("post.prefab", &post),
        ("globe.prefab", &globe),
    ]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let root_id = world.id(root).expect("alive");
    let bulb = of(world, root, 0xb2);
    let bulb_id = world.id(bulb).expect("alive");
    let relink = |prefab| Operation::Set {
        entity: root_id,
        component: "PrefabRoot".into(),
        path: "0".to_owned(),
        value: Value::Prefab(prefab),
    };
    let lit = world.hash().content;
    let mut log = Log::default();
    log.amend(world, relink(post)).expect("relinked");
    // A prefab whose bulb's ID is the lamp's. The post's undo alone would find that ID taken.
    log.amend(world, relink(globe)).expect("relinked");
    let globed = world.hash().content;
    assert_eq!(log.edits().len(), 1);
    for _ in 0..2 {
        log.undo(world).expect("the lamp again");
        assert_eq!(world.hash().content, lit);
        assert_eq!(world.entity(bulb_id), Some(bulb), "under its handle");
        log.redo(world).expect("the globe again");
        assert_eq!(world.hash().content, globed);
    }
    check_ids(world);
}

/// An instance given another prefab, or none, keeps the scene's own entities under its old one's.
///
/// Each goes under the entity of its old parent's ID if there's one, or else to the nearest above
/// it, warning `ecs.prefab_left`. Undo and redo give each the parent it had. They're refused where
/// another author has moved one since.
#[test]
fn a_change_of_an_instances_prefab_keeps_the_scenes_own_entities() {
    let post = post();
    let globe = LAMP.replace("(\"bulb\")", "(\"globe\")");
    let (mut cx, [lamp, post, globe]) = with([
        ("lamp.prefab", LAMP),
        ("post.prefab", &post),
        ("globe.prefab", &globe),
    ]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let root_id = world.id(root).expect("alive");
    let bulb_id = world.id(of(world, root, 0xb2)).expect("alive");
    let (hat, pin) = (id(0x4a7), id(0x914));
    let mut log = Log::default();
    for (entity, parent) in [(hat, bulb_id), (pin, hat)] {
        let create = Operation::Create {
            entity: Some(entity),
            parent: Some(parent),
            components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
        };
        log.apply(world, create).expect("tools may");
    }
    let handles = [hat, pin].map(|own| world.entity(own));
    let up = |world: &World, own| {
        let up = world.parent(world.entity(own)?).expect("alive")?;
        world.id(up)
    };
    let relink = |prefab| Operation::Set {
        entity: root_id,
        component: "PrefabRoot".into(),
        path: "0".to_owned(),
        value: Value::Prefab(prefab),
    };
    let remove = Operation::Remove {
        entity: root_id,
        component: "PrefabRoot".into(),
    };
    let before = world.dump();
    let logged = crate::testing::logged();
    let left = || {
        let codes = logged.codes.try_iter();
        codes.filter(|code| code == "ecs.prefab_left").count()
    };
    for (change, parent, warned) in [
        (relink(globe), bulb_id, 0),
        (relink(post), root_id, 1),
        (remove, root_id, 1),
    ] {
        let said = change.to_string();
        log.apply(world, change).expect(&said);
        assert_eq!([hat, pin].map(|own| world.entity(own)), handles, "{said}");
        assert_eq!([up(world, hat), up(world, pin)], [Some(parent), Some(hat)]);
        assert_eq!(left(), warned, "{said}");
        check_ids(world);
        let after = world.dump();
        log.undo(world).expect(&said);
        assert_eq!(world.dump(), before, "{said}");
        log.redo(world).expect(&said);
        assert_eq!(world.dump(), after, "{said}");
        log.undo(world).expect(&said);
        assert_eq!(left(), 0, "each parent is exactly as it was: {said}");
    }

    // Another author puts more under the new prefab's, and moves what the change moved.
    let mut other = Log::default();
    log.apply(world, relink(post)).expect("relinked");
    assert_eq!(left(), 1);
    let inner_id = world.id(of(world, root, 0xd4)).expect("alive");
    let cap = id(0xca9);
    let create = Operation::Create {
        entity: Some(cap),
        parent: Some(inner_id),
        components: Vec::new(),
    };
    other.apply(world, create).expect("made");
    let name = Operation::Add {
        entity: cap,
        component: "Name".into(),
        value: Name("cap".to_owned()).to_value(),
    };
    other.apply(world, name).expect("named");
    let away = Operation::Reparent {
        entity: hat,
        parent: None,
    };
    other.apply(world, away).expect("moved");
    let refused = log.undo(world).expect_err("the other's to move");
    assert_eq!(refused.code(), "ops.overwrites", "{refused:#}");
    assert!(other.undo(world).expect("put back"));
    log.undo(world).expect("the lamp again");
    let ups = |world: &World| [hat, cap].map(|own| up(world, own));
    assert_eq!(ups(world), [Some(bulb_id), Some(root_id)]);
    assert_eq!(left(), 1, "the cap's, not taken with the post's entities");
    log.redo(world).expect("the post again");
    assert_eq!(ups(world), [Some(root_id), Some(inner_id)]);
    other
        .apply(world, Operation::Delete { entity: hat })
        .expect("deleted");
    log.undo(world).expect("the lamp again, without it");
    assert_eq!(world.entity(hat), None);
    check_ids(world);
}

/// A prefab's text of bare entities, each an ID and its parent's (none for the root).
#[cfg(feature = "dev")]
fn bare(entities: &[(u64, Option<u64>)]) -> Arc<str> {
    let mut text = String::from("(\n    entities: {\n");
    for &(id, parent) in entities {
        text.push_str(&match parent {
            None => format!("        \"{id:016x}\": (),\n"),
            Some(up) => format!(
                "        \"{id:016x}\": (\n            Parent: (\"{up:016x}\"),\n        ),\n"
            ),
        });
    }
    text.push_str("    },\n)\n");
    text.into()
}

/// When the prefab's file drops an entity and puts its child in its place, the child moves
/// out first and doesn't go with it.
#[cfg(feature = "dev")]
#[test]
fn an_entity_whose_prefab_parent_goes_moves_out_first() {
    let chain = bare(&[(1, None), (2, Some(1)), (3, Some(2))]);
    let (mut cx, [prefab]) = with([("chain.prefab", &chain)]);
    let world = cx.world_mut();
    let root = prefab.spawn(world, Transform::IDENTITY).expect("spawned");
    let middle = of(world, root, 2);
    let shorter = bare(&[(1, None), (3, Some(1))]);
    refit(world, prefab, shorter);
    assert!(!world.contains(middle), "gone");
    let last = of(world, root, 3);
    assert_eq!(world.parent(last).expect("alive"), Some(root));
    world.save_scene(&[root]).expect("saved whole");
    check_ids(world);
}

/// As its prefab's file gives an entity under a new one with a later ID, the instance spawns
/// both, each under its parent.
#[cfg(feature = "dev")]
#[test]
fn an_instance_spawns_what_its_prefab_gives_now_parents_first() {
    let alone = bare(&[(1, None)]);
    let (mut cx, [prefab]) = with([("alone.prefab", &alone)]);
    let world = cx.world_mut();
    let root = prefab.spawn(world, Transform::IDENTITY).expect("spawned");
    let nested = bare(&[(1, None), (5, Some(9)), (9, Some(1))]);
    refit(world, prefab, nested);
    let (up, under) = (of(world, root, 9), of(world, root, 5));
    assert_eq!(world.parent(up).expect("alive"), Some(root));
    assert_eq!(world.parent(under).expect("alive"), Some(up));
    world.save_scene(&[root]).expect("saved whole");
    check_ids(world);
}

/// A duplicate refuses a given ID that an instance copy's entity would take, or take from
/// another entity.
///
/// The ID drawn for an instance copy leaves free the IDs its entities take.
#[test]
fn a_duplicates_instances_copies_take_the_ids_mixed_from_theirs() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let root_id = world.id(root).expect("alive");
    let mut log = Log::default();
    let child = Operation::Create {
        entity: None,
        parent: Some(root_id),
        components: Vec::new(),
    };
    log.apply(world, child).expect("an entity of its own");
    let copy = id(0xa0a0);
    let bulb = linked(copy, id(0xb2)).expect("an ID");
    let duplicate = |copies| Operation::Duplicate {
        entity: root_id,
        copies,
    };
    let error = log.apply(world, duplicate(vec![copy, bulb]));
    assert_eq!(error.expect_err("its bulb's").code(), "ops.bad_copies");
    let taken = Operation::Create {
        entity: Some(bulb),
        parent: None,
        components: Vec::new(),
    };
    log.apply(world, taken).expect("made");
    let error = log.apply(world, duplicate(vec![copy, id(0xc0c0)]));
    assert_eq!(error.expect_err("its bulb's, taken").code(), "ecs.id_taken");

    // The ID the world draws next, with its copy's bulb's ID taken.
    let next = {
        let mut probe = world.clone();
        let drawn = probe.spawn(Transform::IDENTITY);
        probe.id(drawn).expect("alive")
    };
    let taken = Operation::Create {
        entity: Some(linked(next, id(0xb2)).expect("an ID")),
        parent: None,
        components: Vec::new(),
    };
    log.apply(world, taken).expect("made");
    log.apply(world, duplicate(Vec::new())).expect("copied");
    let Some([Operation::Duplicate { copies, .. }]) = log.undoable() else {
        panic!("a duplicate");
    };
    let copied = world.entity(copies[0]).expect("copied");
    assert_ne!(copies[0], next, "drawn again");
    assert_eq!(
        world.parent(of(world, copied, 0xb2)).expect("alive"),
        Some(copied)
    );
    world.save_scene(&[copied]).expect("saved whole");
    check_ids(world);
}

/// An instance an undo restores (after a delete or relink) takes the prefab file's changes
/// made meanwhile. A redo removes what it took.
#[cfg(feature = "dev")]
#[test]
fn an_instance_an_undo_puts_back_takes_what_its_prefab_changed_meanwhile() {
    let post = post();
    let (mut cx, [lamp, post]) = with([("lamp.prefab", LAMP), ("post.prefab", &post)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let root_id = world.id(root).expect("alive");
    let mut log = Log::default();
    log.apply(world, Operation::Delete { entity: root_id })
        .expect("deleted");
    let shaded = with_child(LAMP, 0xc5, "shade");
    refit(world, lamp, Arc::clone(&shaded));
    log.undo(world).expect("put back");
    let shade = of(world, root, 0xc5);
    assert_eq!(world.parent(shade).expect("alive"), Some(root));
    world.save_scene(&[root]).expect("saved whole");

    let relink = Operation::Set {
        entity: root_id,
        component: "PrefabRoot".into(),
        path: "0".to_owned(),
        value: Value::Prefab(post),
    };
    log.apply(world, relink).expect("relinked");
    refit(world, lamp, with_child(&shaded, 0xc6, "cap"));
    log.undo(world).expect("the lamp again");
    let cap = of(world, root, 0xc6);
    let cap_id = world.id(cap).expect("alive");
    world.save_scene(&[root]).expect("saved whole");
    log.redo(world).expect("the post again");
    assert_eq!(world.entity(cap_id), None, "taken out with the lamp's");
    log.undo(world).expect("the lamp again");
    assert_eq!(world.entity(cap_id), Some(cap), "under its handle");
    world.save_scene(&[root]).expect("saved whole");
    check_ids(world);
}

/// Undoing a link takes out what the prefab's file gave the instance since: an entity, one moved
/// under another, and a component of its root. What the root had of its own stays.
///
/// That's a link that spawned the instance. A save as a prefab links what's there, and its undo is
/// an unlink.
#[cfg(feature = "dev")]
#[test]
fn a_link_undone_takes_out_what_its_prefabs_file_gave_since() {
    let first = bare(&[(1, None), (2, Some(1)), (3, Some(1))]);
    let (mut cx, [lamp, prefab]) = with([("lamp.prefab", LAMP), ("bare.prefab", &first)]);
    let world = cx.world_mut();
    let swapped = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let plain = world.spawn((Transform::IDENTITY, Name("mine".to_owned())));
    let [swapped_id, plain_id] = [swapped, plain].map(|root| world.id(root).expect("alive"));
    let before = world.dump();
    let mut log = Log::default();
    let swap = Operation::Set {
        entity: swapped_id,
        component: "PrefabRoot".into(),
        path: "0".to_owned(),
        value: Value::Prefab(prefab),
    };
    let link = Operation::Add {
        entity: plain_id,
        component: "PrefabRoot".into(),
        value: PrefabRoot(prefab).to_value(),
    };
    log.apply(world, swap).expect("swapped");
    log.apply(world, link).expect("linked");
    // The file gives its root two components, puts an entity under another, and gives a third.
    let given = r#"Name: ("bare"), Lamp: (color: (1.0, 1.0, 1.0, 1.0), bright: 1.0, aim: None)"#;
    let more = bare(&[(1, None), (2, Some(1)), (3, Some(2)), (4, Some(1))]);
    let more = more.replacen(
        "\"0000000000000001\": ()",
        &format!("\"0000000000000001\": ({given})"),
        1,
    );
    refit(world, prefab, more.into());
    for root in [swapped, plain] {
        assert!(world.get::<Lamp>(root).is_some());
        assert_eq!(
            world.parent(of(world, root, 3)).ok(),
            Some(Some(of(world, root, 2)))
        );
    }
    assert_eq!(world.get::<Name>(plain), Some(&Name("mine".to_owned())));
    let after = world.dump();
    for _ in 0..2 {
        while log.undo(world).expect("undone") {}
        assert_eq!(world.dump(), before);
        while log.redo(world).expect("redone") {}
        assert_eq!(world.dump(), after);
    }
    check_ids(world);
}

/// Code reads an instance's link but can't change it, because the entities under it would be
/// another prefab's.
#[test]
fn code_reads_an_instances_link_but_cant_change_it() {
    let post = post();
    let (mut cx, [lamp, post]) = with([("lamp.prefab", LAMP), ("post.prefab", &post)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let content = world.hash().content;
    for (path, value) in [
        ("0", Value::Prefab(post)),
        ("", PrefabRoot(post).to_value()),
    ] {
        let error = world.set_field(root, "PrefabRoot", path, &value);
        let error = error.expect_err("the world's to set");
        assert_eq!(error.code(), "reflect.read_only", "{error:#}");
    }
    let read = world.get_field(root, "PrefabRoot", "0");
    assert_eq!(read.ok(), Some(Value::Prefab(lamp)));
    assert_eq!(world.hash().content, content, "nothing changed");
}

/// Saving is refused for an instance entity code made a root or put under an unsaved entity.
///
/// A load would return it to its prefab parent. Under a saved entity, it's saved there.
#[test]
fn an_instances_entity_is_saved_under_a_parent_the_scene_saves() {
    let (mut cx, [lamp]) = with([("lamp.prefab", LAMP)]);
    let world = cx.world_mut();
    let root = lamp.spawn(world, Transform::IDENTITY).expect("spawned");
    let bulb = of(world, root, 0xb2);
    let elsewhere = world.spawn(Transform::IDENTITY);
    for parent in [None, Some(elsewhere)] {
        world.set_parent(bulb, parent).expect("code may");
        let error = world.save_scene(&[root]).expect_err("put back as it loads");
        assert_eq!(error.code(), "scene.prefab_parent", "{error:#}");
    }
    let own = world.spawn(Transform::IDENTITY);
    world.set_parent(own, Some(root)).expect("no cycle");
    world.set_parent(bulb, Some(own)).expect("no cycle");
    let text = world.save_scene(&[root]).expect("saved");
    let mut loaded = world.emptied();
    loaded.load_scene(&text).expect("loaded");
    let moved = loaded.entity(world.id(bulb).expect("alive"));
    let up = loaded.parent(moved.expect("loaded")).expect("alive");
    assert_eq!(up.and_then(|up| loaded.id(up)), world.id(own));
}
