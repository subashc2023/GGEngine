//! A model's nodes in a world, of models a context added.

#[cfg(feature = "dev")]
use gg_core::math::DVec3;
use gg_core::math::Vec3;

use std::sync::Arc;

use gg_world::WorldInternal;

#[cfg(feature = "dev")]
use crate::MeshDraw;
use crate::ecs::check_ids;
use crate::ecs::*;
use crate::model::tests::{added, imported};
#[cfg(feature = "dev")]
use crate::models::Nodes;
use crate::reflect::{Reflect, Value};
use crate::{Context, Model, ModelNode, ModelRoot, Name, Transform};

/// A context with model "m", of [`imported`], and a root spawned.
fn spawned() -> (Context, Model, Entity) {
    let mut cx = Context::seeded(1);
    let (model, _) = added(&mut cx, "m", imported());
    let root = model.spawn(cx.world_mut(), Transform::IDENTITY);
    (cx, model, root)
}

/// The IDs of `root`'s nodes, by part.
fn node_ids(world: &World, root: Entity) -> Vec<EntityId> {
    let nodes = world.nodes_of(root).into_iter();
    nodes
        .map(|(_, node)| world.id(node).expect("alive"))
        .collect()
}

/// A scene saves only a root, and loading respawns its nodes under the same IDs. Saving a
/// node, or a root with a child the game gave a node, is refused.
#[test]
fn a_scene_saves_a_models_root_alone_and_its_load_spawns_the_nodes() {
    let (mut cx, model, root) = spawned();
    let world = cx.world();
    let text = world.save_scene(&[root]).expect("saved");
    let root_id = world.id(root).expect("alive");
    assert!(text.contains(&format!("\"{root_id}\"")), "{text}");
    assert!(text.contains("ModelRoot: (\"m\")"), "{text}");
    assert!(!text.contains("ModelNode"), "nodes aren't saved: {text}");
    let mut loaded = world.emptied();
    let roots = loaded.load_scene(&text).expect("loaded");
    assert_eq!(roots, [loaded.entity(root_id).expect("loaded")]);
    assert_eq!(node_ids(&loaded, roots[0]), node_ids(world, root));
    assert_eq!(
        loaded.hash().content,
        world.hash().content,
        "the same entities"
    );
    assert_eq!(loaded.get::<ModelRoot>(roots[0]), Some(&ModelRoot(model)));

    let node = world.nodes_of(root)[0].1;
    assert_eq!(
        world.save_scene(&[node]).expect_err("a node").code(),
        "ecs.model_node"
    );
    let world = cx.world_mut();
    let held = world.spawn(Transform::IDENTITY);
    world.set_parent(held, Some(node)).expect("code may");
    let error = world.save_scene(&[root]).expect_err("a child of a node");
    assert_eq!(error.code(), "scene.model_node");
    // Nor does a scene give an entity a node's component.
    let text = "(\n    entities: {\n        \"0000000000000100\": (\n            ModelNode: (0),\n        ),\n    },\n)\n";
    let error = world.emptied().load_scene(text).expect_err("the world's");
    assert_eq!(error.code(), "reflect.read_only", "{error:#}");
}

/// Tools give, change and remove a root's model, with exact undo and redo, and its nodes
/// follow.
///
/// Tools copy a root with nodes under IDs mixed from the copy's ID. They can't change a node,
/// put anything under one, or give an entity a `ModelNode`.
#[test]
fn tools_change_a_models_root_and_never_its_nodes() {
    let (mut cx, model, root) = spawned();
    let mut one = imported();
    one.parts.truncate(1);
    let (other, _) = added(&mut cx, "n", one);
    let world = cx.world_mut();
    let root_id = world.id(root).expect("alive");
    let first = node_ids(world, root);
    let node = first[0];
    let apply = |world: &mut World, mut operation: Operation| {
        world
            .apply(&mut operation)
            .map(|inverse| (operation, inverse))
    };

    let refused = [
        Operation::Set {
            entity: node,
            component: "Transform".into(),
            path: "scale".into(),
            value: Value::Vec3(Vec3::ONE),
        },
        Operation::Delete { entity: node },
        Operation::Add {
            entity: node,
            component: "Name".into(),
            value: Name("a".to_owned()).to_value(),
        },
        Operation::Remove {
            entity: node,
            component: "Transform".into(),
        },
        Operation::Reparent {
            entity: node,
            parent: None,
        },
        Operation::Duplicate {
            entity: node,
            copies: Vec::new(),
        },
        Operation::Create {
            entity: None,
            parent: Some(node),
            components: Vec::new(),
        },
    ];
    for operation in refused {
        let said = operation.to_string();
        let error = apply(world, operation).map(drop).expect_err(&said);
        assert_eq!(error.code(), "ecs.model_node", "{said}: {error:#}");
    }
    let mut given = Operation::Add {
        entity: root_id,
        component: "ModelNode".into(),
        value: ModelNode(0).to_value(),
    };
    let error = world.apply(&mut given).map(drop).expect_err("the world's");
    assert_eq!(error.code(), "reflect.read_only");

    // Another model, and back.
    let set = Operation::Set {
        entity: root_id,
        component: "ModelRoot".into(),
        path: "0".into(),
        value: Value::Model(other),
    };
    let (_, mut inverse) = apply(world, set.clone()).expect("set");
    assert_eq!(node_ids(world, root).len(), 1, "the other's one node");
    world.undo(&mut inverse).expect("undone");
    assert_eq!(
        node_ids(world, root),
        first,
        "its own again, under their IDs"
    );
    // Rolled back, like a refused edit: the same result.
    let (_, mut inverse) = apply(world, set).expect("set");
    world.roll_back(&mut inverse).expect("rolled back");
    assert_eq!(node_ids(world, root), first);

    // Taken away, and given back.
    let remove = Operation::Remove {
        entity: root_id,
        component: "ModelRoot".into(),
    };
    let (_, mut inverse) = apply(world, remove).expect("removed");
    assert_eq!(node_ids(world, root), [], "its nodes gone with it");
    world.undo(&mut inverse).expect("undone");
    assert_eq!(node_ids(world, root), first);
    world.undo(&mut inverse).expect("redone");
    assert_eq!(node_ids(world, root), []);
    world.undo(&mut inverse).expect("undone again");

    // Made with one, and unmade, its nodes with it.
    let create = Operation::Create {
        entity: None,
        parent: None,
        components: vec![("ModelRoot".into(), ModelRoot(model).to_value())],
    };
    let (create, mut inverse) = apply(world, create).expect("made");
    let made = world
        .entity(create.entity().expect("its ID"))
        .expect("alive");
    assert_eq!(node_ids(world, made).len(), 4);
    let entities = world.entities(None).map_or(0, |entities| entities.len());
    world.undo(&mut inverse).expect("unmade");
    let after = world.entities(None).map_or(0, |entities| entities.len());
    assert_eq!(after, entities - 5, "the root and its nodes");
    world.undo(&mut inverse).expect("made again");
    assert_eq!(node_ids(world, made).len(), 4);
    // Unmade with any nodes its model has by then, like after its file changed.
    #[cfg(feature = "dev")]
    {
        let was = world.assets().nodes(model).expect("added").clone();
        let mut fewer = was.clone();
        fewer.parts.truncate(1);
        world.assets_mut().set_nodes(model, fewer);
        world.fit_model(model, &was);
        assert_eq!(node_ids(world, made).len(), 1);
        world
            .undo(&mut inverse)
            .expect("unmade, its one node with it");
        assert_eq!(world.entity(create.entity().expect("its ID")), None);
        world.assets_mut().set_nodes(model, was);
        world.undo(&mut inverse).expect("made again");
        let before_fit = world.version();
        world.fit_model(model, &world.assets().nodes(model).expect("added").clone());
        assert_ne!(
            world.version(),
            before_fit,
            "reloading a model bumps world.version() so entity-list caches see node renames"
        );
    }

    // A copy has its own nodes. `copies` names only the root, like a scene does.
    let duplicate = Operation::Duplicate {
        entity: root_id,
        copies: Vec::new(),
    };
    let (duplicate, mut inverse) = apply(world, duplicate).expect("copied");
    let copy_id = duplicate.entity().expect("its copy's ID");
    let Operation::Duplicate { copies, .. } = &duplicate else {
        unreachable!("a duplicate");
    };
    assert_eq!(copies, &[copy_id], "the root alone");
    let copy = world.entity(copy_id).expect("alive");
    let mixed: Vec<_> = (0..4)
        .map(|i| node_id(copy_id, i).expect("an ID"))
        .collect();
    assert_eq!(node_ids(world, copy), mixed);
    world.undo(&mut inverse).expect("uncopied");
    assert_eq!(world.entity(copy_id), None);
    world.undo(&mut inverse).expect("copied again");
    assert_eq!(node_ids(world, copy), mixed);
    // Once its undo let its IDs go, it's applied again under them, like a replay does.
    world.undo(&mut inverse).expect("uncopied");
    world.release(inverse);
    let mut again = duplicate.clone();
    world.apply(&mut again).expect("copied under its IDs");
    assert_eq!(
        node_ids(world, world.entity(copy_id).expect("alive")),
        mixed
    );
}

/// Tools may take what code attached to a node out from under it. Undone, or refused partway, that
/// puts it back there, where no tool may put it.
#[test]
fn a_tools_move_out_from_under_a_node_undoes() {
    let (mut cx, _, root) = spawned();
    let part = r#"(entities: {"0000000000000001": (), "0000000000000002": (Parent: ("0000000000000001"))})"#;
    let assets = cx.world_mut().assets_mut();
    let prefab = assets.add_prefab("a.prefab".into(), "a.prefab".into(), Some(part.into()));
    let world = cx.world_mut();
    let instance = prefab.spawn(world, Transform::IDENTITY).expect("spawned");
    let given = world.children(instance).expect("alive").next();
    let held = world.spawn(Transform::IDENTITY);
    let node = world.nodes_of(root)[0].1;
    for attached in [held, given.expect("a part")] {
        world.set_parent(attached, Some(node)).expect("code may");
    }
    let id = |entity| world.id(entity).expect("alive");
    let [held, given, instance, root] = [held, given.expect("a part"), instance, root].map(id);
    let up = |world: &World, id| {
        let entity = world.entity(id).expect("alive");
        world.parent(entity).expect("alive")
    };
    let before = world.hash().content;
    let refused = Operation::Delete {
        entity: "00000000000000ff".parse().expect("an ID"),
    };
    let moves = [
        Operation::Reparent {
            entity: held,
            parent: None,
        },
        Operation::ReparentInPlace {
            entity: held,
            parent: Some(root),
        },
        // An entity its prefab gives, back under its instance.
        Operation::Reparent {
            entity: given,
            parent: Some(instance),
        },
        Operation::Delete { entity: held },
    ];
    for operation in moves {
        let said = operation.to_string();
        let mut log = Log::default();
        let both = vec![operation.clone(), refused.clone()];
        let error = log.apply_all(world, both).map(drop).expect_err(&said);
        assert_eq!(error.code(), "ecs.no_entity", "{said}: {error:#}");
        assert_eq!(world.hash().content, before, "{said}");
        log.apply(world, operation).expect(&said);
        let after = world.hash().content;
        assert_ne!(after, before, "{said}");
        for _ in 0..2 {
            assert!(log.undo(world).expect(&said));
            assert_eq!(world.hash().content, before, "{said}");
            assert_eq!([held, given].map(|id| up(world, id)), [Some(node); 2]);
            assert!(log.redo(world).expect(&said));
            assert_eq!(world.hash().content, after, "{said}");
        }
        assert!(log.undo(world).expect(&said));
        log.clear(world);
        check_ids(world);
    }
}

/// A duplicate's given IDs go only to their copies. A node copy whose mixed ID is one of them
/// draws another ID, like when the mixed ID is taken.
#[test]
fn a_duplicates_given_ids_go_to_their_copies_alone() {
    let (mut cx, _, root) = spawned();
    let world = cx.world_mut();
    // The root and s are under e, and q under s. Copies go breadth-first, the nodes before q.
    let [e, s, q] = [(); 3].map(|()| world.spawn(Transform::IDENTITY));
    for (child, parent) in [(root, e), (s, e), (q, s)] {
        world.set_parent(child, Some(parent)).expect("no cycle");
    }
    let id = |n| EntityId::new(n).expect("not zero");
    let root_copy = id(0x2002);
    // q's copy given the ID the copy of the root's first node would mix.
    let crafted = node_id(root_copy, 0).expect("an ID");
    let mut duplicate = Operation::Duplicate {
        entity: world.id(e).expect("alive"),
        copies: vec![id(0x2001), root_copy, id(0x2003), crafted],
    };
    let inverse = world.apply(&mut duplicate).expect("copied");
    check_ids(world);
    let q_copy = world.entity(crafted).expect("q's copy");
    let s_copy = world.entity(id(0x2003)).expect("s's copy");
    assert_eq!(world.parent(q_copy).expect("alive"), Some(s_copy));
    let nodes = node_ids(world, world.entity(root_copy).expect("alive"));
    assert_eq!(nodes.len(), 4);
    assert!(!nodes.contains(&crafted), "{nodes:?}");
    world.release(inverse);
}

/// As its model changes, nodes keep what code gave them but take the model's draws and changed
/// transforms.
///
/// Nodes whose parts go, go. Draws a restore left out come back, even where code took one. A node
/// code despawned stays gone.
#[cfg(feature = "dev")]
#[test]
fn nodes_fit_their_model_as_it_changes_keeping_what_code_gave_them() {
    let (mut cx, model, root) = spawned();
    let was = cx.world().assets().nodes(model).expect("added").clone();
    let world = cx.world_mut();
    let nodes = world.nodes_of(root);
    let (turned, mirror) = (nodes[0].1, nodes[3].1);
    world
        .insert(turned, Name("turned".to_owned()))
        .expect("code may");
    let moved = Transform {
        translation: DVec3::new(0.0, 9.0, 0.0),
        ..Transform::IDENTITY
    };
    world.insert(mirror, moved).expect("code may");

    let mut now = was.clone();
    now.parts[0].transform = Transform::IDENTITY;
    now.draws.swap(0, 1);
    world.assets_mut().set_nodes(model, now.clone());
    world.fit_model(model, &was);
    assert_eq!(world.nodes_of(root), nodes, "the same nodes");
    assert_eq!(world.get::<Name>(turned), Some(&Name("turned".to_owned())));
    assert_eq!(world.get::<Transform>(turned), Some(&Transform::IDENTITY));
    assert_eq!(
        world.get::<Transform>(mirror),
        Some(&moved),
        "code's, the model's as it was"
    );
    let draw = |node: usize| world.get::<MeshDraw>(nodes[node].1).copied();
    assert_eq!(
        [draw(1), draw(2), draw(3)],
        [now.draws[0], now.draws[1], now.draws[1]].map(Some)
    );

    let hidden = world.remove::<MeshDraw>(nodes[2].1).expect("alive");
    assert!(hidden.is_some(), "code may take a node's draw away");
    world.despawn(mirror).expect("code may");
    // Left out, like a restore leaves the draws out.
    world.remove::<MeshDraw>(nodes[1].1).expect("alive");
    world.redraw_nodes();
    let draw = |node: usize| world.get::<MeshDraw>(nodes[node].1).copied();
    assert_eq!([draw(1), draw(2)], [now.draws[0], now.draws[1]].map(Some));
    assert_eq!(
        world.nodes_of(root),
        nodes[..3],
        "the node code took away stays away"
    );
    assert_eq!(world.get::<Transform>(turned), Some(&Transform::IDENTITY));

    // Two parts fewer.
    let mut fewer = now.clone();
    fewer.parts.truncate(2);
    world.assets_mut().set_nodes(model, fewer);
    world.fit_model(model, &now);
    assert_eq!(world.nodes_of(root), nodes[..2]);
    assert_eq!(world.get::<Name>(turned), Some(&Name("turned".to_owned())));
}

/// As its model's file gains or loses a part, what code attached to a node stays under that node,
/// or goes under the root if the node goes, warning `ecs.node_left`.
///
/// A node in the same place stays, with what code gave it.
#[cfg(feature = "dev")]
#[test]
fn what_code_attached_to_a_node_stays_as_its_model_changes() {
    let (mut cx, model, root) = spawned();
    let was = cx.world().assets().nodes(model).expect("added").clone();
    let world = cx.world_mut();
    let nodes = world.nodes_of(root);
    let ids = node_ids(world, root);
    let held = [0, 2, 3].map(|part: usize| {
        let held = world.spawn(Transform::IDENTITY);
        world
            .set_parent(held, Some(nodes[part].1))
            .expect("code may");
        held
    });
    let under = world.spawn(Transform::IDENTITY);
    world.set_parent(under, Some(held[2])).expect("code may");
    world
        .insert(nodes[0].1, Name("turned".to_owned()))
        .expect("code may");
    let logged = crate::testing::logged();
    let left = || {
        let codes = logged.codes.try_iter();
        codes.filter(|code| code == "ecs.node_left").count()
    };
    let fit = |world: &mut World, was: &Nodes, now: &Nodes| {
        world.assets_mut().set_nodes(model, now.clone());
        world.fit_model(model, was);
        check_ids(world);
    };
    let ups = |world: &World| held.map(|held| world.parent(held).ok().flatten());

    // A part more. Then its third part moves from under the first to the root.
    let mut more = was.clone();
    more.parts.push(was.parts[3].clone());
    fit(world, &was, &more);
    assert_eq!(world.nodes_of(root)[..4], nodes);
    assert_eq!(world.nodes_of(root).len(), 5);
    let mut moved = more.clone();
    moved.parts[2].parent = None;
    fit(world, &more, &moved);
    assert_eq!(node_ids(world, root)[..4], ids);
    let third = world.nodes_of(root)[2].1;
    assert_eq!(world.parent(third).ok(), Some(Some(root)));
    assert_eq!(ups(world), [nodes[0].1, third, nodes[3].1].map(Some));
    assert_eq!(left(), 0);

    let mut fewer = moved.clone();
    fewer.parts.truncate(2);
    fit(world, &moved, &fewer);
    assert_eq!(world.nodes_of(root), nodes[..2]);
    assert_eq!(ups(world), [nodes[0].1, root, root].map(Some));
    assert_eq!(world.parent(under).ok(), Some(Some(held[2])));
    assert_eq!(left(), 2);
    let name = world.get::<Name>(nodes[0].1);
    assert_eq!(name, Some(&Name("turned".to_owned())));
}

/// An undo that puts a model's nodes back fits them to its file as it is now.
///
/// It takes added and moved parts, and keeps a transform code gave.
#[cfg(feature = "dev")]
#[test]
fn nodes_an_undo_puts_back_fit_their_model_as_it_is_now() {
    let (mut cx, model, root) = spawned();
    let (other, _) = added(&mut cx, "n", imported());
    let file = |text: &str| {
        let root = format!("\"0000000000000001\": (ModelRoot: (\"{text}\"), Transform: ())");
        Some(format!("(\n    entities: {{\n        {root},\n    }},\n)\n").into())
    };
    let assets = cx.world_mut().assets_mut();
    let [linked, swapped] = [("m", "a.prefab"), ("n", "b.prefab")]
        .map(|(model, path)| assets.add_prefab(path.into(), path.into(), file(model)));
    let world = cx.world_mut();
    let instance = linked.spawn(world, Transform::IDENTITY).expect("spawned");
    let first = world.assets().nodes(model).expect("added").clone();
    let set = |root, component: &str, value| Operation::Set {
        entity: root,
        component: component.to_owned().into(),
        path: "0".into(),
        value,
    };
    let [root_id, instance_id] = [root, instance].map(|root| world.id(root).expect("alive"));
    let edits = [
        (root, Operation::Delete { entity: root_id }),
        (root, set(root_id, "ModelRoot", Value::Model(other))),
        (
            root,
            Operation::Remove {
                entity: root_id,
                component: "ModelRoot".into(),
            },
        ),
        (
            instance,
            set(instance_id, "PrefabRoot", Value::Prefab(swapped)),
        ),
    ];
    let own = Transform {
        translation: DVec3::new(0.0, 9.0, 0.0),
        ..Transform::IDENTITY
    };
    for (root, edit) in edits {
        let said = edit.to_string();
        world.assets_mut().set_nodes(model, first.clone());
        world.fit_model(model, &first);
        let turned = world.nodes_of(root)[0].1;
        world.insert(turned, own).expect("code may");
        let mut log = Log::default();
        log.apply(world, edit).expect(&said);
        let mut now = first.clone();
        now.parts.push(first.parts[3].clone());
        now.parts[1].transform = own;
        now.parts[2].parent = None;
        world.assets_mut().set_nodes(model, now.clone());
        world.fit_model(model, &first);
        for _ in 0..2 {
            log.undo(world).expect(&said);
            let nodes = world.nodes_of(root);
            assert_eq!(nodes.len(), 5, "{said}");
            assert_eq!(world.parent(nodes[2].1).ok(), Some(Some(root)), "{said}");
            for moved in [0, 1] {
                assert_eq!(world.get::<Transform>(nodes[moved].1), Some(&own), "{said}");
            }
            check_ids(world);
            log.redo(world).expect(&said);
        }
        log.undo(world).expect(&said);
        log.clear(world);
        world.assets_mut().set_nodes(model, first.clone());
        world.fit_model(model, &now);
    }
}

/// A scene edit moving a model's root moves only the root. Its nodes, absent from the file,
/// stay.
#[cfg(feature = "dev")]
#[test]
fn a_scene_edit_leaves_a_models_nodes_alone() {
    let (cx, _, root) = spawned();
    let world = cx.world();
    let old = world.save_scene(&[root]).expect("saved");
    let new = old.replacen(
        "translation: (0.0, 0.0, 0.0)",
        "translation: (1.0, 0.0, 0.0)",
        1,
    );
    assert_ne!(new, old);
    let edit = world.scene_edit(Some(&old), &new).expect("an edit");
    let root_id = world.id(root).expect("alive");
    let crate::ecs::SceneEdit::Changes(operations) = edit else {
        panic!("changes, of what's there: {edit:?}");
    };
    let ids: Vec<_> = operations.iter().map(Operation::entity).collect();
    assert_eq!(ids, [Some(root_id)], "{operations:?}");
}

/// A node is called by its model name or a `Name` code gives it. An unnamed node, an entity
/// with neither, and a dead entity are called nothing.
#[test]
fn a_models_node_is_called_by_its_name_in_the_model() {
    let mut cx = Context::seeded(1);
    let mut named = imported();
    named.parts[0].name = Some(Arc::from("frame"));
    let (model, _) = added(&mut cx, "m", named);
    let world = cx.world_mut();
    let root = model.spawn(world, Transform::IDENTITY);
    let nodes = world.nodes_of(root);
    let (framed, unnamed) = (nodes[0].1, nodes[1].1);
    assert_eq!(world.name(framed), Some("frame"));
    assert_eq!(world.name(unnamed), None);
    assert_eq!(world.name(root), None, "a root is no node");
    world
        .insert(framed, Name("held".to_owned()))
        .expect("code may");
    assert_eq!(world.name(framed), Some("held"));
    let plain = world.spawn((Transform::IDENTITY, Name("plain".to_owned())));
    assert_eq!(world.name(plain), Some("plain"));
    world.despawn(plain).expect("alive");
    assert_eq!(world.name(plain), None, "dead");
}
