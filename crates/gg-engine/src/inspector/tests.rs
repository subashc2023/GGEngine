use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::mem;
use std::rc::Rc;

use egui::PointerButton::{Primary, Secondary};
use egui::ecolor::Hsva;
use gg_core::math::{self, DVec3, EulerRot, Quat, Vec2, Vec3, Vec4};
use gg_world::WorldInternal;

use super::entities::{Tree, row_label};
use super::*;
use crate::edits::Authors;
use crate::reflect::Ident;
use crate::reflect::fixtures::{Everything, Form, Inner, everything, same_snapshots, snapshot};
use crate::{Camera, Component, Entity, Light, LightKind, Projection, Sprite, Tick, Transform};

/// The command that creates an empty entity, the last of `parent`'s children or a root at the
/// origin.
fn empty(parent: Option<EntityId>) -> Command {
    let world = World::default();
    Preset::Empty
        .create(&world, parent, DVec3::ZERO)
        .expect("an empty entity needs no type")
}

fn id(world: &World, entity: Entity) -> EntityId {
    world.id(entity).expect("alive")
}

type Text = (String, egui::Rect);

thread_local! {
    /// The run's side of a test's Inspector.
    ///
    /// It holds the authors' logs of the world the Inspector edits, and the queue its edits go in.
    static RUN: RefCell<(Authors, Authored)> = RefCell::default();
}

/// Sends `pass` like the panels, then applies what it sent like the run.
fn make(inspector: &mut Inspector, world: &mut World, pass: Pass) {
    send(inspector, world, pass);
    apply(inspector, world);
}

/// Sends `pass` like the panels, for the run to apply.
fn send(inspector: &mut Inspector, world: &World, pass: Pass) {
    RUN.with_borrow_mut(|(_, authored)| inspector.queue(world, pass, authored));
}

/// Applies the edits sent, like the run as a frame starts, then updates the Inspector.
fn apply(inspector: &mut Inspector, world: &mut World) {
    RUN.with_borrow_mut(|(authors, authored)| {
        authored.done.clear();
        for (tag, edit, _) in authored.take_edits() {
            let done = authors.edit(world, edit);
            authored.done.push((tag, done));
        }
    });
    update(inspector, world);
}

/// Updates the Inspector as it updates itself.
///
/// The Inspector goes to `world` if it is another world, and takes what the run did with the
/// edits sent.
fn update(inspector: &mut Inspector, world: &World) {
    inspector.follow_world(world.serial());
    RUN.with_borrow_mut(|(_, authored)| inspector.answered(world, authored));
    inspector.share_picks();
}

impl Inspector {
    /// Sets the field `edit` names of the entity with ID `id`, if any, and applies it.
    ///
    /// Like the panels, the set is part of the edit going on.
    fn set_now(&mut self, world: &mut World, id: Option<EntityId>, edit: Edit) {
        if let Some(id) = id {
            RUN.with_borrow_mut(|(_, authored)| self.set(world, authored, id, edit, false));
        }
        apply(self, world);
    }
}

/// Whether no edit waits in the run's queue.
fn none_sent() -> bool {
    RUN.with_borrow(|(_, authored)| authored.edits.is_empty())
}

/// Names the edits sent and not yet applied, in order.
///
/// - A set is `Set` and its gesture's place among the sets' gestures.
/// - An undo is `Undo`.
/// - A create is `Create`.
fn sent_names() -> Vec<String> {
    RUN.with_borrow(|(_, authored)| {
        let mut gestures = Vec::new();
        let names = authored.edits.iter().map(|(_, edit)| match edit {
            edits::Edit::Amend { gesture, .. } => {
                let at = gestures.iter().position(|known| known == gesture);
                let at = at.unwrap_or_else(|| {
                    gestures.push(*gesture);
                    gestures.len() - 1
                });
                format!("Set {at}")
            }
            edits::Edit::Undo { .. } => "Undo".to_owned(),
            edits::Edit::Apply { operations, .. }
                if matches!(operations[..], [Operation::Create { .. }]) =>
            {
                "Create".to_owned()
            }
            other => panic!("not a set, an undo or a create: {other:?}"),
        });
        names.collect()
    })
}

/// The Inspector's log of `world`, as the run keeps it, if it has edited it.
fn log_of<'a>(authors: &'a Authors, world: &World) -> Option<&'a Log> {
    let mut logs = authors.logs(world);
    logs.find(|&(name, _)| name == AUTHOR).map(|(_, log)| log)
}

/// How many edits the Inspector's log of `world` can undo.
fn logged(world: &World) -> usize {
    RUN.with_borrow(|(authors, _)| log_of(authors, world).map_or(0, |log| log.edits().len()))
}

/// The edit the Inspector's log of `world` would undo next.
fn undoable(world: &World) -> Option<Vec<Operation>> {
    RUN.with_borrow(|(authors, _)| log_of(authors, world)?.undoable().map(<[_]>::to_vec))
}

/// What waits for the run, as the Inspector draws it for `world`.
fn pending(inspector: &Inspector, world: &World) -> Pending {
    RUN.with_borrow(|(authors, _)| inspector.pending(log_of(authors, world)))
}

/// Draws both panels side by side, each in its own half of `ui`, like the dock.
///
/// First it makes the link's pick, like a pass. The Entities panel takes the rest of its half
/// below its rows.
fn panels(inspector: &mut Inspector, world: &World, ui: &mut egui::Ui, pass: &mut Pass) {
    inspector.follow(world);
    let (left, right) = ui.max_rect().split_left_right_at_fraction(0.5);
    let entities = egui::UiBuilder::new().id_salt("Entities").max_rect(left);
    ui.scope_builder(entities, |ui| inspector.entities(world, ui, pass));
    let inspect = egui::UiBuilder::new().id_salt("Inspector").max_rect(right);
    let pending = pending(inspector, world);
    ui.scope_builder(inspect, |ui| {
        inspector.inspect(world, ui, pass, &pending, Play::Stopped)
    });
}

/// Returns the texts and the edit count. The run then applies the edits.
fn frame(
    inspector: &mut Inspector,
    world: &mut World,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
) -> (Vec<Text>, usize) {
    frame_ticking(inspector, world, ctx, time, events, true)
}

/// Like [`frame`], but the run applies its edits only if `tick`.
///
/// Otherwise the edits wait, as for a lockstep tick.
fn frame_ticking(
    inspector: &mut Inspector,
    world: &mut World,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
    tick: bool,
) -> (Vec<Text>, usize) {
    let (shapes, made) = frame_shapes(inspector, world, ctx, time, events, tick);
    (texts_in(&shapes), made)
}

fn texts_in(shapes: &[egui::epaint::ClippedShape]) -> Vec<Text> {
    let painted = crate::testing::painted(shapes).into_iter();
    let texts = painted.filter_map(|shape| match shape {
        egui::Shape::Text(text) => {
            Some((text.galley.text().to_owned(), text.visual_bounding_rect()))
        }
        _ => None,
    });
    texts.collect()
}

/// The component menus' buttons in `shapes`, in painting order.
///
/// Each button is its frame and the bounds of its dots. The dots are three circles of [`DOT`]'s
/// radius, painted just after the frame.
fn find_menus(shapes: &[egui::epaint::ClippedShape]) -> Vec<(egui::Rect, egui::Rect)> {
    let mut frame = egui::Rect::NOTHING;
    let mut dots = Vec::new();
    for clipped in shapes {
        match &clipped.shape {
            egui::Shape::Rect(shape) => frame = shape.rect,
            egui::Shape::Circle(dot) if dot.radius == DOT => {
                let size = egui::Vec2::splat(2.0 * DOT);
                dots.push((frame, egui::Rect::from_center_size(dot.center, size)));
            }
            _ => {}
        }
    }
    let (menus, rest) = dots.as_chunks::<3>();
    assert!(rest.is_empty(), "three dots a menu: {dots:?}");
    menus
        .iter()
        .map(|[first, _, last]| (first.0, first.1.union(last.1)))
        .collect()
}

/// The menu on the row of `header`, a component's name: its button and dots.
fn menu_on(menus: &[(egui::Rect, egui::Rect)], header: egui::Rect) -> (egui::Rect, egui::Rect) {
    let on_row = menus
        .iter()
        .find(|(button, _)| button.y_range().contains(header.center().y));
    *on_row.unwrap_or_else(|| panic!("no menu on {header:?}'s row: {menus:?}"))
}

/// Like [`frame_ticking`], but returns its shapes and edit count.
fn frame_shapes(
    inspector: &mut Inspector,
    world: &mut World,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
    tick: bool,
) -> (Vec<egui::epaint::ClippedShape>, usize) {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 4000.0));
    let input = egui::RawInput {
        screen_rect: Some(screen),
        time: Some(time),
        events,
        ..egui::RawInput::default()
    };
    let mut made = 0;
    let mut output = ctx.run_ui(input, |ui| {
        let mut pass = Pass::default();
        panels(inspector, world, ui, &mut pass);
        made = pass.sets.len();
        if tick {
            make(inspector, world, pass);
        } else {
            send(inspector, world, pass);
        }
    });
    output.textures_delta.clear();
    (output.shapes, made)
}

/// Runs three frames and returns the last one's text. A grid lays out unseen in its first frame.
fn frames(inspector: &mut Inspector, world: &mut World, ctx: &egui::Context) -> Vec<String> {
    let mut texts = Vec::new();
    for time in 0..3 {
        let (shown, edits) = frame(inspector, world, ctx, f64::from(time), Vec::new());
        assert_eq!(edits, 0, "drawing edits nothing");
        texts = shown;
    }
    texts.into_iter().map(|(text, _)| text).collect()
}

#[test]
fn drawing_the_panels_changes_nothing() {
    let mut world = World::default();
    let turned = Transform {
        rotation: Quat::from_rotation_z(1.0),
        ..Transform::IDENTITY
    };
    let turned = world.spawn(turned);
    let lost = Transform {
        rotation: Quat::from_xyzw(f32::NAN, 0.0, 0.0, 1.0),
        ..Transform::IDENTITY
    };
    let lost = world.spawn(lost);
    // Transparent: premultiplying alpha would lose its color.
    let sprite = Sprite {
        color: Vec4::new(0.3, 0.6, 0.9, 0.0),
        ..Sprite::default()
    };
    let tinted = world.spawn((Transform::IDENTITY, sprite));
    let odd = Everything {
        count: 200,
        angle: f32::NAN,
        offset: Vec3::new(f32::INFINITY, 0.0, 0.0),
        maybe: Some(Inner {
            level: 0,
            name: "kept".to_owned(),
        }),
        form: Form::Box {
            size: Vec2::ONE,
            turn: 0.5,
        },
        list: vec![1, 2, 3],
        ..everything()
    };
    let odd = world.spawn(odd);
    let [first, second] = [0, 1].map(|_| world.spawn(Transform::IDENTITY));
    for child in [first, second] {
        world.set_parent(child, Some(turned)).expect("no cycle");
    }
    let before = snapshot(&world);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let texts = frames(&mut inspector, &mut world, &ctx);
    for text in [
        "6 entities",
        "Entity",
        "Nothing picked: pick an entity in the Entities panel",
    ] {
        assert!(texts.iter().any(|shown| shown == text), "{text}: {texts:?}");
    }
    let shown: [(Entity, &[&str]); 4] = [
        (turned, &["Transform", "translation", "rotation", "scale"]),
        (lost, &["rotation", "[NaN, 0, 0, 1]"]),
        (
            tinted,
            &["Sprite", "color", "texture", "rect", "[1]", "LinearClamp"],
        ),
        (
            odd,
            &[
                "Everything",
                "count",
                "200",
                "angle",
                "NaN",
                "offset",
                "\u{2007}inf",
                "Box",
                "size",
                "maybe",
                "Some",
                "kept",
                "[2]",
                "level",
                "pair",
                "0",
                // Negative integers (`inner.level`, the pair's) follow a minus sign as wide as
                // a digit.
                "\u{2212}1",
                "\u{2212}4",
                "handle",
                "opaque",
            ],
        ),
    ];
    for (entity, names) in shown {
        inspector.pick(id(&world, entity));
        let texts = frames(&mut inspector, &mut world, &ctx);
        let header = format!("Entity {}", id(&world, entity));
        for name in names.iter().copied().chain([header.as_str()]) {
            assert!(texts.iter().any(|text| text == name), "{name}: {texts:?}");
        }
        let clash = texts.iter().find(|text| text.contains(" use of "));
        assert_eq!(clash, None, "egui saw an ID twice");
    }
    let [one, two] = [first, second].map(|child| id(&world, child));
    let children = format!("Children: {one}, {two}");
    let parent = id(&world, turned).to_string();
    for (entity, names) in [
        (turned, [children.as_str(), "Transform"]),
        (first, ["Parent", parent.as_str()]),
    ] {
        inspector.pick(id(&world, entity));
        let texts = frames(&mut inspector, &mut world, &ctx);
        for name in names {
            assert!(texts.iter().any(|text| text == name), "{name}: {texts:?}");
        }
    }
    assert!(same_snapshots(&snapshot(&world), &before));
}

#[test]
fn a_parent_lists_its_first_16_children() {
    let mut world = World::default();
    let parent = world.spawn(Transform::IDENTITY);
    let parent_id = id(&world, parent);
    assert_eq!(children(&world, parent_id), None);
    let kids: Vec<Entity> = (0..18).map(|_| world.spawn(Transform::IDENTITY)).collect();
    for &kid in &kids {
        world.set_parent(kid, Some(parent)).expect("no cycle");
    }
    let shown = kids[..16].iter().map(|&kid| id(&world, kid).to_string());
    let shown: Vec<String> = shown.collect();
    let shown = format!("Children: {}", shown.join(", "));
    let listed = children(&world, parent_id);
    assert_eq!(listed, Some(format!("{shown} and 2 more")));
    for &kid in &kids[16..] {
        world.set_parent(kid, None).expect("a root");
    }
    assert_eq!(children(&world, parent_id), Some(shown));
}

/// Pressed and released in one frame (egui's tap).
fn click(button: egui::PointerButton, at: egui::Pos2) -> Vec<egui::Event> {
    let button = |pressed| egui::Event::PointerButton {
        pos: at,
        button,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    vec![egui::Event::PointerMoved(at), button(true), button(false)]
}

fn enter() -> Vec<egui::Event> {
    vec![egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]
}

/// Press, move and release, each in its own frame.
fn drag(from: egui::Pos2, to: egui::Pos2) -> [Vec<egui::Event>; 3] {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    [
        vec![egui::Event::PointerMoved(from), button(from, true)],
        vec![egui::Event::PointerMoved(to)],
        vec![button(to, false)],
    ]
}

/// The first `name` drawn at or after the text `after`.
fn find(texts: &[Text], after: &str, name: &str) -> egui::Rect {
    let start = texts.iter().position(|(text, _)| text == after);
    let start = start.unwrap_or_else(|| panic!("no {after}: {texts:?}"));
    let found = texts[start..].iter().find(|(text, _)| text == name);
    found.unwrap_or_else(|| panic!("no {name}: {texts:?}")).1
}

/// Where the last of `names` is.
///
/// Each name found is the first at or after the previous one. So `["rect", "[1]", "X"]` finds the
/// x button of a field's second element.
fn find_after(texts: &[Text], names: &[&str]) -> egui::Rect {
    let mut at = 0;
    for name in names {
        let found = texts[at..].iter().position(|(text, _)| text == name);
        at += found.unwrap_or_else(|| panic!("no {name} of {names:?}: {texts:?}"));
    }
    texts[at].1
}

/// What's drawn just right of `label` on its row: its field's widget.
fn next_to(texts: &[Text], label: egui::Rect) -> &Text {
    let row = |rect: &egui::Rect| (rect.center().y - label.center().y).abs() < 4.0;
    let right = texts.iter();
    let right = right.filter(|(_, rect)| row(rect) && rect.min.x > label.max.x);
    let nearest = right.min_by(|a, b| a.1.min.x.total_cmp(&b.1.min.x));
    nearest.expect("a widget beside the label")
}

/// The middle of [`next_to`]'s widget.
fn beside(texts: &[Text], label: egui::Rect) -> egui::Pos2 {
    next_to(texts, label).1.center()
}

#[test]
fn the_find_field_picks_an_entity_by_a_pasted_id() {
    let mut world = World::default();
    let [first, second, gone] = [0, 1, 2].map(|_| world.spawn(Transform::IDENTITY));
    let [first, second, gone] = [first, second, gone].map(|entity| id(&world, entity));
    world
        .despawn(world.entity(gone).expect("alive"))
        .expect("alive");
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let texts = run(&mut inspector, &mut world, Vec::new());
    let texts = run(
        &mut inspector,
        &mut world,
        click(Primary, magnifier(&texts)),
    );
    let field = find_field(&texts);
    let bad = "no entity's name has `5F3A9C0E12B47D68`, and `5F3A9C0E12B47D68` isn't an entity's \
               ID: an ID is 16 lowercase hex digits, not all zero, such as `5f3a9c0e12b47d68`";
    let missing = format!("no entity has ID {gone}");
    for (typed, picked, says) in [
        (format!(" \"{first}\" "), first, None),
        ("5F3A9C0E12B47D68".to_owned(), first, Some(bad)),
        (gone.to_string(), first, Some(missing.as_str())),
        (second.to_string(), second, None),
    ] {
        inspector.find.clear();
        run(&mut inspector, &mut world, click(Primary, field));
        run(
            &mut inspector,
            &mut world,
            vec![egui::Event::Text(typed.clone())],
        );
        let texts = run(&mut inspector, &mut world, enter());
        assert_eq!(inspector.picked, Some(picked), "{typed}");
        let header = format!("Entity {picked}");
        assert!(texts.iter().any(|(text, _)| *text == header), "{texts:?}");
        let shown = |says: &str| texts.iter().any(|(text, _)| text == says);
        match says {
            Some(says) => assert!(shown(says), "{says}: {texts:?}"),
            None => assert!(!shown(bad) && !shown(&missing), "{texts:?}"),
        }
    }
}

fn called(name: &str) -> Name {
    Name(name.to_owned())
}

fn row_text(world: &World, entity: Entity) -> String {
    row_label(world, id(world, entity)).text().to_owned()
}

/// A name with line breaks shows on one line in its row, and its `Name` keeps the breaks.
///
/// It shows on one line because the rows' heights assume each row is one line.
#[test]
fn a_row_shows_a_name_with_line_breaks_on_one_line() {
    let mut world = World::default();
    let names = [
        ("two\nlines", "two lines"),
        ("a\r\nb\rc", "a b c"),
        ("one", "one"),
    ];
    for (name, shown) in names {
        let entity = world.spawn(called(name));
        assert_eq!(row_text(&world, entity), shown);
        assert_eq!(world.name(entity), Some(name));
    }
}

/// Names in a field and in an option.
///
/// A one-field tuple struct shows alone, and sets at its path or whole. An enum
/// variant's field keeps its label.
#[derive(Clone, Component)]
struct Shaped {
    name: Name,
    maybe: Option<Name>,
    form: Form,
}

fn shaped() -> Shaped {
    Shaped {
        name: called("Bob"),
        maybe: Some(called("Cy")),
        form: Form::Circle(2.5),
    }
}

/// The Inspector's heading, not the row, names the entity and gives its ID.
#[test]
fn an_entitys_row_shows_its_name_alone_and_the_inspector_its_id() {
    let mut world = World::default();
    let named = world.spawn((called("Ada"), Transform::IDENTITY));
    let plain = world.spawn(Transform::IDENTITY);
    world.spawn((called(" "), Transform::IDENTITY));
    let [named_id, plain_id] = [named, plain].map(|entity| id(&world, entity));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let texts = frames(&mut inspector, &mut world, &ctx);
    assert!(texts.iter().any(|text| text == "Ada"), "{texts:?}");
    let unnamed = texts.iter().filter(|text| *text == "Entity").count();
    assert_eq!(unnamed, 2, "{texts:?}");
    let ids = [named_id, plain_id].map(|id| id.to_string());
    let detailed = |text: &String| ids.iter().any(|id| text.contains(id.as_str()));
    assert!(!texts.iter().any(detailed), "{texts:?}");
    assert!(
        !texts.iter().any(|text| text.contains("Transform")),
        "{texts:?}"
    );
    for (picked, heading) in [
        (named_id, format!("Ada, entity {named_id}")),
        (plain_id, format!("Entity {plain_id}")),
    ] {
        inspector.pick(picked);
        let texts = frames(&mut inspector, &mut world, &ctx);
        assert!(texts.contains(&heading), "{heading}: {texts:?}");
    }
    inspector.pick(named_id);
    world.despawn(named).expect("alive");
    let texts = frames(&mut inspector, &mut world, &ctx);
    let despawned = format!("Entity {named_id} was despawned");
    assert!(texts.contains(&despawned), "{texts:?}");
}

#[test]
fn a_tuple_of_one_field_shows_its_field_without_a_label() {
    let mut world = World::default();
    let named = world.spawn(called("Ada"));
    let shape = world.spawn(shaped());
    let [parent, child] = [(); 2].map(|()| world.spawn(()));
    world.set_parent(child, Some(parent)).expect("no cycle");
    let parent = id(&world, parent).to_string();
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    // An enum variant's field keeps its label, `0`.
    let picks: [(Entity, &[&str], usize); 3] = [
        (named, &["Name", "Ada"], 0),
        (child, &["Parent", parent.as_str()], 0),
        (shape, &["name", "Bob", "maybe", "Some", "Cy", "Circle"], 1),
    ];
    for (entity, names, zeros) in picks {
        inspector.pick(id(&world, entity));
        let texts = frames(&mut inspector, &mut world, &ctx);
        for name in names {
            assert!(texts.iter().any(|text| text == name), "{name}: {texts:?}");
        }
        let labels = texts.iter().filter(|text| *text == "0").count();
        assert_eq!(labels, zeros, "{texts:?}");
    }
}

/// The paths are `0` as a component, and `name.0` in a field.
#[test]
fn a_tuple_of_one_field_is_set_at_its_own_path_or_whole() {
    let mut world = World::default();
    let named = world.spawn(called("Ada"));
    let shape = world.spawn(shaped());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    // Clicked left of the text (cursor first), then typed.
    let mut texts = Vec::new();
    for (entity, after, name) in [
        (named, "Name", "Ada"),
        (shape, "Shaped", "Bob"),
        (shape, "maybe", "Cy"),
    ] {
        inspector.pick(id(&world, entity));
        let shown = run(&mut inspector, &mut world, Vec::new());
        let rect = find(&shown, after, name);
        run(
            &mut inspector,
            &mut world,
            click(Primary, egui::pos2(rect.min.x - 3.0, rect.center().y)),
        );
        let typed = vec![egui::Event::Text("x".to_owned())];
        texts = run(&mut inspector, &mut world, typed);
    }
    assert!(inspector.refusals.is_empty(), "{texts:?}");
    assert_eq!(world.get::<Name>(named), Some(&called("xAda")));
    let held = world.get::<Shaped>(shape).expect("shaped");
    assert_eq!(held.name, called("xBob"));
    assert_eq!(held.maybe, Some(called("xCy")));
    let row = |(text, rect): &Text| text == "xAda" && rect.max.x < 800.0;
    assert!(texts.iter().any(row), "{texts:?}");
}

#[test]
fn a_value_refused_for_a_tuple_of_one_field_shows_under_it() {
    let mut world = World::default();
    let entity = world.spawn(shaped());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let refused = Edit {
        component: "Shaped".to_owned(),
        path: "name.0".to_owned(),
        value: Value::UInt(1),
    };
    inspector.set_now(&mut world, inspector.picked, refused);
    let says = format!(
        "can't set `Shaped.name.0` of entity {}: expected String, got UInt",
        id(&world, entity)
    );
    let mut time = 0.0;
    let mut texts = Vec::new();
    for _ in 0..3 {
        time += 1.0;
        texts = frame(&mut inspector, &mut world, &ctx, time, Vec::new()).0;
    }
    let (name, message) = (find(&texts, "name", "Bob"), find(&texts, "Bob", &says));
    assert!(message.min.y > name.max.y, "{texts:?}");
}

#[test]
fn widgets_set_the_fields_they_show() {
    let mut world = World::default();
    let odd = Everything {
        maybe: Some(Inner {
            level: 0,
            name: "kept".to_owned(),
        }),
        form: Form::Box {
            size: Vec2::ONE,
            turn: 0.5,
        },
        // Infinite, as code may leave it. A typed number sets it back.
        offset: Vec3::new(f32::INFINITY, -0.0, 3.0),
        ..everything()
    };
    let entity = world.spawn(odd.clone());
    // Transparent: premultiplying alpha would lose its color. Its bits move as egui's popup
    // passes it through gamma.
    let tint = Vec4::new(0.3, 0.6, 0.9, 0.0);
    let sprite = Sprite {
        color: tint,
        ..Sprite::default()
    };
    let sprite = world.spawn(sprite);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    inspector.pick(id(&world, entity));
    let mut texts = run(&mut inspector, &mut world, Vec::new());
    // Typed as a person would: clicked (selecting its text), typed over, entered.
    let typed: [(&[&str], &str); 5] = [
        (&["maybe", "level"], "1"),
        (&["rect", "[1]", "X"], "0.75"),
        (&["form", "turn"], "90"),
        (&["angle"], "999"),
        (&["offset", "X"], "1e39"),
    ];
    for (anchor, typed) in typed {
        let at = beside(&texts, find_after(&texts, anchor));
        run(&mut inspector, &mut world, click(Primary, at));
        let text = vec![egui::Event::Text(typed.to_owned())];
        run(&mut inspector, &mut world, text);
        texts = run(&mut inspector, &mut world, enter());
    }
    assert!(inspector.refusals.is_empty(), "{texts:?}");
    let all = world.get::<Everything>(entity).expect("everything");
    let Form::Box { turn, .. } = all.form else {
        panic!("still a box: {:?}", all.form);
    };
    assert!((turn - std::f32::consts::FRAC_PI_2).abs() < 1e-6, "{turn}");
    let expected = Everything {
        maybe: Some(Inner {
            level: 1,
            name: "kept".to_owned(),
        }),
        rect: [Vec2::ZERO, Vec2::new(0.75, 1.0)],
        form: Form::Box {
            size: Vec2::ONE,
            turn,
        },
        // Typed past its max, it stops at the f32 the field takes.
        angle: 3.2,
        // Past f32's range, it stops at the f32 maximum, not infinity.
        offset: Vec3::new(f32::MAX, -0.0, 3.0),
        ..odd
    };
    assert_eq!(all, &expected);

    inspector.pick(id(&world, sprite));
    let texts = run(&mut inspector, &mut world, Vec::new());
    let at = egui::pos2(
        find(&texts, "texture", "None").min.x + 10.0,
        find(&texts, "Sprite", "color").center().y,
    );
    let opened = run(&mut inspector, &mut world, click(Primary, at));
    // Kept open a while, because egui passes it through gamma each frame.
    for _ in 0..3 {
        run(&mut inspector, &mut world, Vec::new());
    }
    let bits = |color: Vec4| color.to_array().map(f32::to_bits);
    let set = world.get::<Sprite>(sprite).expect("a sprite").color;
    assert_eq!(bits(set), bits(tint));
    let away = click(Primary, egui::pos2(1500.0, 3900.0));
    run(&mut inspector, &mut world, away);
    let at = beside(&texts, find(&texts, "Sprite", "sampler"));
    let texts = run(&mut inspector, &mut world, click(Primary, at));
    let at = find(&texts, "sampler", "NearestRepeat").center();
    run(&mut inspector, &mut world, click(Primary, at));
    let set = world.get::<Sprite>(sprite).expect("a sprite");
    assert_eq!(set.sampler, crate::Sampler::NearestRepeat);
    assert_eq!(bits(set.color), bits(tint));
    let copy = opened.iter().any(|(text, _)| text == "📋");
    assert!(copy, "the color's popup opened: {opened:?}");
}

#[test]
fn a_gray_keeps_the_hue_picked_for_it() {
    // White (untinted), and a gray that gamma's round trip moves. Each runs with a tick each
    // frame, and with frames whose sets wait for a tick.
    for gray in [Vec4::ONE, Vec4::new(0.9, 0.9, 0.9, 1.0)] {
        for every_frame in [true, false] {
            a_gray_keeps_its_hue(gray, every_frame);
        }
    }
}

fn a_gray_keeps_its_hue(gray: Vec4, every_frame: bool) {
    let mut world = World::default();
    let sprite = Sprite {
        color: gray,
        ..Sprite::default()
    };
    let sprite = world.spawn(sprite);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for (i, events) in [events, Vec::new(), Vec::new()].into_iter().enumerate() {
            time += 1.0;
            let tick = every_frame || i == 2;
            texts = frame_ticking(inspector, world, &ctx, time, events, tick).0;
        }
        texts
    };
    inspector.pick(id(&world, sprite));
    let texts = run(&mut inspector, &mut world, Vec::new());
    let at = egui::pos2(
        find(&texts, "texture", "None").min.x + 10.0,
        find(&texts, "Sprite", "color").center().y,
    );
    let opened = run(&mut inspector, &mut world, click(Primary, at));
    // The popup's hue slider: found by its tooltip, below the first row, about halfway along.
    let copy = find(&opened, "📋", "📋");
    let x = copy.center().x + 70.0;
    let below = (0..100).map(|step| copy.max.y + 4.0 * step as f32);
    let hue = below.into_iter().find(|&y| {
        let moved = vec![egui::Event::PointerMoved(egui::pos2(x, y))];
        let texts = run(&mut inspector, &mut world, moved);
        texts.iter().any(|(text, _)| text == "Hue")
    });
    let hue = egui::pos2(x, hue.expect("the hue's slider") + 4.0);
    // Clicked: a drag would pick again each frame it's held.
    run(&mut inspector, &mut world, click(Primary, hue));
    let color = world.get::<Sprite>(sprite).expect("a sprite").color;
    let still = color.x == color.y && color.y == color.z;
    // Picking only a hue leaves it gray, though gamma may move its last bits.
    assert!(
        still && (color - gray).abs().max_element() < 1e-6,
        "{color}"
    );
    // Saturated from the square above the slider, it takes the picked hue, not red.
    let square = egui::pos2(x, hue.y - 250.0);
    for events in drag(square, square + egui::vec2(5.0, 0.0)) {
        run(&mut inspector, &mut world, events);
    }
    let [r, g, b, a] = world.get::<Sprite>(sprite).expect("a sprite").color.into();
    let picked = Hsva::from_rgba_unmultiplied(r, g, b, a);
    assert!(
        picked.s > 0.3 && (0.2..0.8).contains(&picked.h),
        "{gray}: {picked:?}"
    );
}

#[test]
fn angles_typed_stay_while_a_system_renormalizes_the_rotation() {
    let typed = Quat::from_rotation_z(math::to_radians(200.0));
    let mut world = World::default();
    let turned = Transform {
        rotation: typed,
        ..Transform::IDENTITY
    };
    let entity = world.spawn(turned);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    // The widget keeps the typed 200°. From only the rotation, it shows -160°.
    let id = egui::Id::unique(("inspector rotation", "Transform", "rotation"));
    ctx.data_mut(|data| data.insert_temp(id, (typed, [0.0f32, 0.0, 200.0])));
    // A bit off in each component, as renormalizing each tick leaves it.
    let nudged = typed.to_array().map(|x| f32::from_bits(x.to_bits() + 1));
    world
        .get_mut::<Transform>(entity)
        .expect("a transform")
        .rotation = Quat::from_array(nudged).normalize();
    // egui draws the number apart from its suffix, after a figure space for a sign.
    let texts = frames(&mut inspector, &mut world, &ctx);
    assert!(
        texts.iter().any(|text| text == "\u{2007}200.0"),
        "{texts:?}"
    );
    world
        .get_mut::<Transform>(entity)
        .expect("a transform")
        .rotation = Quat::from_rotation_z(math::to_radians(10.0));
    let texts = frames(&mut inspector, &mut world, &ctx);
    assert!(texts.iter().any(|text| text == "\u{2007}10.0"), "{texts:?}");
    // Before the tick, frames draw the rotation as the set will make it: the typed angles stay.
    ctx.data_mut(|data| data.insert_temp(id, (typed, [0.0f32, 0.0, 200.0])));
    let set = Edit {
        component: "Transform".to_owned(),
        path: "rotation".to_owned(),
        value: Value::Quat(typed),
    };
    send(
        &mut inspector,
        &world,
        Pass {
            sets: vec![set],
            ..Pass::default()
        },
    );
    frame_ticking(&mut inspector, &mut world, &ctx, 3.0, Vec::new(), false);
    apply(&mut inspector, &mut world);
    let texts = frames(&mut inspector, &mut world, &ctx);
    assert!(
        texts.iter().any(|text| text == "\u{2007}200.0"),
        "{texts:?}"
    );
}

#[test]
fn an_edit_applies_at_the_next_tick_to_the_entity_picked_as_it_was_made() {
    let mut world = World::default();
    let [a, b] = [(); 2].map(|()| world.spawn(everything()));
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, a));
    let count = |value| Edit {
        component: "Everything".to_owned(),
        path: "count".to_owned(),
        value,
    };
    for value in [7, 200] {
        send(
            &mut inspector,
            &world,
            Pass {
                sets: vec![count(Value::UInt(value))],
                ..Pass::default()
            },
        );
    }
    inspector.pick(id(&world, b));
    let counts = |world: &World| {
        [a, b].map(|entity| world.get::<Everything>(entity).expect("everything").count)
    };
    assert_eq!(counts(&world), [42, 42]);
    apply(&mut inspector, &mut world);
    assert_eq!(counts(&world), [7, 42]);
    assert_eq!(logged(&world), 1);
    // The earlier entity's refusal isn't shown beside this one's same field.
    assert!(inspector.refusals.is_empty());
}

#[test]
fn a_value_refused_shows_beside_its_field_until_one_is_set() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let count = |value| Edit {
        component: "Everything".to_owned(),
        path: "count".to_owned(),
        value,
    };
    inspector.set_now(&mut world, inspector.picked, count(Value::UInt(200)));
    let refused = format!(
        "can't set `Everything.count` of entity {}: 200 is above the field's max, 100",
        id(&world, entity)
    );
    let texts = frames(&mut inspector, &mut world, &ctx);
    assert!(texts.contains(&refused), "{texts:?}");
    assert_eq!(
        world.get::<Everything>(entity).expect("everything").count,
        42
    );
    inspector.set_now(&mut world, inspector.picked, count(Value::UInt(99)));
    assert_eq!(
        world.get::<Everything>(entity).expect("everything").count,
        99
    );
    let texts = frames(&mut inspector, &mut world, &ctx);
    assert!(!texts.contains(&refused), "{texts:?}");
    inspector.set_now(&mut world, inspector.picked, count(Value::UInt(200)));
    let other = world.spawn(everything());
    inspector.pick(id(&world, other));
    assert!(inspector.refusals.is_empty());
}

/// A field's handle to a gone entity shows the handle, not the ID of the entity now in its slot.
#[test]
fn the_despawned_are_named_by_what_they_were_shown_by() {
    let mut world = World::default();
    let gone = world.spawn(Transform::IDENTITY);
    world.despawn(gone).expect("alive");
    // Takes the slot `gone` left, because the last slot freed is reused first.
    let occupant = world.spawn(Transform::IDENTITY);
    let holder = world.spawn(Everything {
        target: Some(gone),
        ..everything()
    });
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, holder));
    let texts = frames(&mut inspector, &mut world, &ctx);
    assert!(texts.contains(&gone.to_string()), "{texts:?}");
    let taken = id(&world, occupant).to_string();
    assert!(!texts.contains(&taken), "{texts:?}");
    let picked = id(&world, holder);
    world.despawn(holder).expect("alive");
    let texts = frames(&mut inspector, &mut world, &ctx);
    let despawned = format!("Entity {picked} was despawned");
    assert!(texts.contains(&despawned), "{texts:?}");
}

/// Ctrl (Cmd on macOS) with `key`, and Shift if `shift`.
fn shortcut(key: egui::Key, shift: bool) -> Vec<egui::Event> {
    let modifiers = match shift {
        true => Modifiers::COMMAND.plus(Modifiers::SHIFT),
        false => Modifiers::COMMAND,
    };
    vec![egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }]
}

/// Press at `at`, three moves right, release, each in its own frame.
fn slide(at: egui::Pos2) -> Vec<Vec<egui::Event>> {
    let button = |pressed, pos| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let to = |step: f32| at + egui::vec2(10.0 * step, 0.0);
    let mut gesture = vec![vec![egui::Event::PointerMoved(at), button(true, at)]];
    gesture.extend([1.0, 2.0, 3.0].map(|step| vec![egui::Event::PointerMoved(to(step))]));
    gesture.push(vec![button(false, to(3.0))]);
    gesture
}

#[test]
fn a_drag_is_one_edit_which_the_keys_undo_and_redo() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        time += 1.0;
        frame(inspector, world, &ctx, time, events)
    };
    // Shown above the fields until the drag's first set, so the fields move as the drag goes on.
    inspector.not_done = Some("can't undo it".to_owned());
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = run(&mut inspector, &mut world, Vec::new()).0;
    }
    let at = beside(&texts, find(&texts, "Everything", "weight"));
    let weight = |world: &World| world.get::<Everything>(entity).expect("everything").weight;
    let mut sets = 0;
    for events in slide(at) {
        sets += run(&mut inspector, &mut world, events).1;
    }
    let dragged = weight(&world);
    assert!(sets > 1 && dragged != 2.5, "{sets} sets, to {dragged}");
    assert_eq!(logged(&world), 1, "one edit");
    for (keys, expected) in [
        (shortcut(egui::Key::Z, false), 2.5),
        (shortcut(egui::Key::Z, true), dragged),
        (shortcut(egui::Key::Z, false), 2.5),
        (shortcut(egui::Key::Y, false), dragged),
    ] {
        run(&mut inspector, &mut world, keys);
        assert_eq!(weight(&world).to_bits(), expected.to_bits());
    }
}

/// An undo over another author's later set is refused, and the refusal offers Undo anyway.
///
/// Undo anyway undoes the edit over the other author's set.
#[test]
fn an_undo_refused_for_another_authors_set_offers_undo_anyway() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let picked = id(&world, entity);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(picked);
    let count = |world: &World| world.get::<Everything>(entity).expect("everything").count;
    let before = count(&world);
    let edit = Edit {
        component: "Everything".to_owned(),
        path: "count".to_owned(),
        value: Value::UInt(7),
    };
    inspector.set_now(&mut world, Some(picked), edit);
    let mut agent = Log::named("`gg`");
    let set = Operation::Set {
        entity: picked,
        component: "Everything".into(),
        path: "count".to_owned(),
        value: Value::UInt(9),
    };
    agent.apply(&mut world, set).expect("applied");
    let undo = Pass {
        chosen: Some(Step::Undo),
        ..Pass::default()
    };
    make(&mut inspector, &mut world, undo);
    let says = inspector.not_done.clone().expect("refused");
    assert!(says.contains("`gg` has set"), "{says}");
    assert_eq!(
        (count(&world), inspector.forcible),
        (9, Some(Step::ForceUndo))
    );
    let mut texts = Vec::new();
    for time in 1..4 {
        texts = frame(
            &mut inspector,
            &mut world,
            &ctx,
            f64::from(time),
            Vec::new(),
        )
        .0;
    }
    let anyway = texts.iter().find(|(text, _)| text == "Undo anyway");
    let (_, button) = anyway.expect("Undo anyway beside the refusal");
    frame(
        &mut inspector,
        &mut world,
        &ctx,
        4.0,
        click(Primary, button.center()),
    );
    assert_eq!(count(&world), before);
    assert_eq!((&inspector.not_done, inspector.forcible), (&None, None));
}

#[test]
fn frames_that_change_nothing_send_nothing() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events, tick| {
        time += 1.0;
        frame_ticking(inspector, world, &ctx, time, events, tick)
    };
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = run(&mut inspector, &mut world, Vec::new(), true).0;
    }
    assert!(none_sent(), "drawing sends nothing");
    let at = beside(&texts, find(&texts, "Everything", "weight"));
    let weight = |world: &World| world.get::<Everything>(entity).expect("everything").weight;
    for _ in 0..2 {
        for events in slide(at) {
            run(&mut inspector, &mut world, events, true);
        }
        // Frames between drags wait for a tick and end no edit.
        for _ in 0..10 {
            run(&mut inspector, &mut world, Vec::new(), false);
        }
        assert!(none_sent(), "idle frames send nothing");
    }
    assert_eq!(logged(&world), 2, "two edits");
    for _ in 0..2 {
        run(
            &mut inspector,
            &mut world,
            shortcut(egui::Key::Z, false),
            true,
        );
    }
    assert_eq!(weight(&world).to_bits(), 2.5f64.to_bits());
}

/// A pass's sets, steps and operations go to the run's queue in order, as edits of the Inspector's
/// author.
///
/// - A gesture's sets go as amends of one gesture. A set of another field begins another.
/// - A step goes as an undo or redo, forced or not.
/// - Each operation goes as an apply of its own.
#[test]
fn a_pass_sends_the_authors_edits_in_order() {
    use Operation::{Add, Create, Duplicate, ReparentInPlace};
    use edits::Edit::{Amend, Apply, Redo, Undo};

    let mut world = World::default();
    let entity = world.spawn(everything());
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let set = |path: &str, value| Edit {
        component: "Everything".to_owned(),
        path: path.to_owned(),
        value,
    };
    let target = Value::Option(Some(Box::new(Value::Entity(entity))));
    let sets = vec![
        set("count", Value::UInt(6)),
        set("count", Value::UInt(7)),
        set("target", target.clone()),
    ];
    let pressed = || Cues {
        pressed: true,
        held: true,
        ..Cues::default()
    };
    let pass = Pass {
        sets,
        cues: pressed(),
        ..Pass::default()
    };
    send(&mut inspector, &world, pass);
    for step in [Step::Undo, Step::Redo, Step::ForceUndo, Step::ForceRedo] {
        let pass = Pass {
            chosen: Some(step),
            ..Pass::default()
        };
        send(&mut inspector, &world, pass);
    }
    let pass = Pass {
        sets: vec![set("count", Value::UInt(8))],
        cues: pressed(),
        ..Pass::default()
    };
    send(&mut inspector, &world, pass);
    let picked = id(&world, entity);
    let operations = vec![
        empty(None),
        Command::Duplicate(vec![picked]),
        Command::Add(picked, "Sprite".to_owned(), Sprite::default().to_value()),
        Command::Reparent(picked, None),
        Command::Rename(picked, "Renamed".to_owned()),
    ];
    let pass = Pass {
        operations,
        ..Pass::default()
    };
    send(&mut inspector, &world, pass);
    let sent = RUN.with_borrow_mut(|(_, authored)| mem::take(&mut authored.edits));
    assert!(
        sent.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "{sent:?}"
    );
    assert!(sent.iter().all(|(_, edit)| edit.author() == AUTHOR));
    let mut edits = sent.into_iter().map(|(_, edit)| edit);
    let mut next = || edits.next().expect("another edit");
    let amend = |edit, path: &str, value| {
        let Amend {
            gesture,
            operations,
            ..
        } = edit
        else {
            panic!("expected an amend, got {edit:?}");
        };
        let set = Operation::Set {
            entity: picked,
            component: "Everything".into(),
            path: path.to_owned(),
            value,
        };
        assert_eq!(operations, [set]);
        gesture
    };
    let first = amend(next(), "count", Value::UInt(6));
    assert_eq!(amend(next(), "count", Value::UInt(7)), first, "one gesture");
    let second = amend(next(), "target", target);
    assert_ne!(second, first, "another field ends the gesture");
    for force in [false, true] {
        assert!(matches!(next(), Undo {force: f, ..} if f == force));
        assert!(matches!(next(), Redo {force: f, ..} if f == force));
    }
    let last = amend(next(), "count", Value::UInt(8));
    assert_ne!(last, second, "steps end the gesture");

    let mut applied = edits.map(|edit| {
        let Apply { operations, .. } = edit else {
            panic!("expected an apply, got {edit:?}");
        };
        let [one]: [_; 1] = operations.try_into().expect("one operation per edit");
        one
    });
    assert!(matches!(applied.next(), Some(Create { parent: None, .. })));
    let entity = picked;
    let sprite = Sprite::default().to_value();
    let renamed = Name("Renamed".to_owned()).to_value();
    let add = |component, value| Add {
        entity,
        component,
        value,
    };
    let expected = [
        Duplicate {
            entity,
            copies: vec![],
        },
        add("Sprite".into(), sprite),
        ReparentInPlace {
            entity,
            parent: None,
        },
        add("Name".into(), renamed),
    ];
    assert_eq!(applied.collect::<Vec<_>>(), expected);
    // Taken from the queue unapplied: nothing answers them.
    inspector.sent.clear();
}

/// - Adds and removes apply when the run applies the Inspector's edits. Undo takes them back.
/// - A remove, like an add, forgets what its component refused.
/// - Either clears a refusal shown above the components. A refused add or remove shows there too.
#[test]
fn components_are_added_and_removed_as_the_run_applies_them() {
    let mut world = World::default();
    let entity = world.spawn((Transform::IDENTITY, everything()));
    world.register::<Sprite>().expect("registered");
    let picked = id(&world, entity);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(picked);
    let refused = |component: &str, path: &str, value| Edit {
        component: component.to_owned(),
        path: path.to_owned(),
        value,
    };
    // Refused sets: one above its bounds, one on a component the entity lacks.
    let count = refused("Everything", "count", Value::UInt(200));
    inspector.set_now(&mut world, Some(picked), count);
    let tint = refused("Sprite", "color", Value::F32(1.0));
    inspector.set_now(&mut world, Some(picked), tint);
    assert_eq!(inspector.refusals.len(), 1);
    let says = inspector.not_done.clone().expect("refused");
    assert!(says.contains("has no `Sprite`"), "{says}");
    let sprite = Sprite {
        color: Vec4::new(0.5, 0.25, 1.0, 1.0),
        ..Sprite::default()
    };
    let tick = |inspector: &mut Inspector, world: &mut World, operations: Vec<Command>| {
        let pass = Pass {
            operations,
            ..Pass::default()
        };
        send(inspector, world, pass);
        apply(inspector, world);
    };
    let added = Command::Add(picked, "Sprite".to_owned(), sprite.to_value());
    let removed = Command::Remove(picked, "Everything".to_owned());
    tick(&mut inspector, &mut world, vec![added, removed]);
    let names: Vec<&str> = world.components_of(entity).expect("alive").collect();
    assert_eq!(names, ["Transform", "Sprite"]);
    let color = world.get::<Sprite>(entity).expect("a sprite").color;
    assert_eq!(color, sprite.color);
    assert!(inspector.refusals.is_empty() && inspector.not_done.is_none());
    assert_eq!(logged(&world), 2);
    // Refused, because the entity has one, and said so above its components.
    let again = Command::Add(
        picked,
        "Transform".to_owned(),
        Transform::IDENTITY.to_value(),
    );
    tick(&mut inspector, &mut world, vec![again]);
    let says = inspector.not_done.clone().expect("refused");
    let starts = format!("can't add `Transform` to {picked}: ");
    assert!(says.starts_with(&starts), "{says}");
    let mut texts = Vec::new();
    for time in 0..3 {
        texts = frame(
            &mut inspector,
            &mut world,
            &ctx,
            f64::from(time),
            Vec::new(),
        )
        .0;
    }
    let heading = format!("Entity {picked}");
    assert!(find(&texts, &says, &says).max.y < find(&texts, &says, &heading).min.y);
    for _ in 0..2 {
        send(
            &mut inspector,
            &world,
            Pass {
                chosen: Some(Step::Undo),
                ..Pass::default()
            },
        );
        apply(&mut inspector, &mut world);
    }
    assert_eq!(inspector.not_done, None);
    assert_eq!(world.get::<Everything>(entity), Some(&everything()));
    assert!(world.get::<Sprite>(entity).is_none());
}

/// - An entity from an instance's prefab says which instance it's of, and marks fields that
///   differ from the prefab. A marked field's context menu reverts it at the next tick, as an
///   edit the Edit menu undoes.
/// - An instance's root says its prefab, beside Unlink. Unlink is one edit, and an undo reverses
///   it.
#[test]
fn an_instances_overrides_are_marked_and_reverted_and_its_root_unlinked() {
    let mut world = World::default();
    world.register::<Name>().expect("registered");
    world.register::<Transform>().expect("registered");
    let text = "(\n    entities: {\n        \"00000000000000a1\": (\n            Name: \
                (\"lamp\"),\n        ),\n        \"00000000000000b2\": (\n            Name: \
                (\"bulb\"),\n            Parent: (\"00000000000000a1\"),\n            Transform: \
                (\n                translation: (0.0, 1.0, 0.0),\n                rotation: (0.0, \
                0.0, 0.0, 1.0),\n                scale: (1.0, 1.0, 1.0),\n            ),\n        \
                ),\n    },\n)\n";
    let lamp = world.assets_mut().add_prefab(
        "lamp.prefab".into(),
        "lamp.prefab".into(),
        Some(text.into()),
    );
    let root = lamp
        .spawn(&mut world, Transform::IDENTITY)
        .expect("spawned");
    let bulb = world
        .children(root)
        .expect("alive")
        .next()
        .expect("its bulb");
    let up = Value::DVec3(DVec3::new(0.0, 5.0, 0.0));
    world
        .set_field(bulb, "Transform", "translation", &up)
        .expect("set");
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, bulb));
    let mut time = 0.0;
    let mut painted = |inspector: &mut Inspector, world: &mut World, events| {
        time += 1.0;
        frame_shapes(inspector, world, &ctx, time, events, true).0
    };
    let mut shapes = Vec::new();
    for _ in 0..3 {
        shapes = painted(&mut inspector, &mut world, Vec::new());
    }
    let mut shown = |inspector: &mut Inspector, world: &mut World, events| {
        texts_in(&painted(inspector, world, events))
    };
    let texts = texts_in(&shapes);
    let root_id = id(&world, root);
    let of = format!("Of the instance of lamp.prefab whose root is lamp, entity {root_id}");
    let selection = ctx.style_of(ctx.theme()).visuals.selection.bg_fill;
    let bars = crate::testing::painted(&shapes).into_iter();
    let bars: Vec<egui::Rect> = bars
        .filter_map(|shape| match shape {
            egui::Shape::Rect(bar) if bar.fill == selection && bar.rect.width() < 2.5 => {
                Some(bar.rect)
            }
            _ => None,
        })
        .collect();
    let marked = |label: egui::Rect| {
        let left = |bar: &egui::Rect| bar.max.x <= label.min.x + 0.5;
        let beside = |bar: &egui::Rect| bar.y_range().contains(label.center().y);
        bars.iter().any(|bar| left(bar) && beside(bar))
    };
    assert!(marked(find(&texts, &of, "translation")), "{bars:?}");
    assert!(
        marked(find(&texts, &of, "Transform")),
        "its header: {bars:?}"
    );
    assert!(
        !marked(find(&texts, &of, "rotation")),
        "as the prefab has it"
    );
    assert!(!marked(find(&texts, &of, "Name")), "as the prefab has it");
    let label = find(&texts, &of, "translation");
    shown(&mut inspector, &mut world, click(Secondary, label.center()));
    let texts = shown(&mut inspector, &mut world, Vec::new());
    let revert = find(&texts, &of, "Revert to Prefab");
    shown(&mut inspector, &mut world, click(Primary, revert.center()));
    let place = |world: &World| world.get::<Transform>(bulb).expect("alive").translation;
    assert_eq!(place(&world), DVec3::new(0.0, 1.0, 0.0), "the prefab's");
    assert_eq!(logged(&world), 1, "one edit");
    let undo = |inspector: &mut Inspector, world: &mut World| {
        send(
            inspector,
            world,
            Pass {
                chosen: Some(Step::Undo),
                ..Pass::default()
            },
        );
        apply(inspector, world);
    };
    undo(&mut inspector, &mut world);
    assert_eq!(place(&world), DVec3::new(0.0, 5.0, 0.0), "undone");

    inspector.pick(root_id);
    let mut texts = Vec::new();
    for _ in 0..2 {
        texts = shown(&mut inspector, &mut world, Vec::new());
    }
    let unlink = find(&texts, "Instance of lamp.prefab", "Unlink");
    shown(&mut inspector, &mut world, click(Primary, unlink.center()));
    assert_eq!(world.get::<crate::PrefabRoot>(root), None, "unlinked");
    undo(&mut inspector, &mut world);
    assert!(
        world.get::<crate::PrefabRoot>(root).is_some(),
        "linked again"
    );
}

#[test]
fn a_number_typed_is_one_edit() {
    // With a tick each frame, and with a tick every other frame. The other frames draw sets that
    // wait for a tick.
    for every in [1, 2] {
        a_number_is_typed(every);
    }
}

fn a_number_is_typed(every: u32) {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut frames = 0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        frames += 1;
        let tick = frames % every == 0;
        frame_ticking(inspector, world, &ctx, f64::from(frames), events, tick)
    };
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = run(&mut inspector, &mut world, Vec::new()).0;
    }
    let at = beside(&texts, find(&texts, "Everything", "weight"));
    let weight = |world: &World| world.get::<Everything>(entity).expect("everything").weight;
    run(&mut inspector, &mut world, click(Primary, at));
    let mut sets = 0;
    for typed in ["0", ".", "7", "5"] {
        let text = vec![egui::Event::Text(typed.to_owned())];
        sets += run(&mut inspector, &mut world, text).1;
    }
    sets += run(&mut inspector, &mut world, enter()).1;
    run(&mut inspector, &mut world, Vec::new());
    assert!(sets > 1 && weight(&world) == 0.75, "{sets} sets");
    assert_eq!(logged(&world), 1, "one edit");
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    run(&mut inspector, &mut world, Vec::new());
    assert_eq!(weight(&world).to_bits(), 2.5f64.to_bits());
}

/// Numbers typed one after another, with Tab between their fields, are an edit each.
#[test]
fn numbers_typed_with_tab_between_them_are_an_edit_each() {
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        time += 1.0;
        frame(inspector, world, &ctx, time, events).0
    };
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = run(&mut inspector, &mut world, Vec::new());
    }
    let at = beside(&texts, find_after(&texts, &["translation", "X"]));
    run(&mut inspector, &mut world, click(Primary, at));
    run(&mut inspector, &mut world, Vec::new());
    // Each number comes after its axis's button.
    let tabs = [egui::Key::Tab; 2];
    for (typed, then) in [("5", &tabs[..]), ("7", &tabs), ("9", &[egui::Key::Enter])] {
        let typed = vec![egui::Event::Text(typed.to_owned())];
        run(&mut inspector, &mut world, typed);
        for &key in then {
            run(&mut inspector, &mut world, press(key));
            run(&mut inspector, &mut world, Vec::new());
        }
    }
    run(&mut inspector, &mut world, Vec::new());
    let translation = |world: &World| world.get::<Transform>(entity).map(|at| at.translation);
    assert_eq!(translation(&world), Some(DVec3::new(5.0, 7.0, 9.0)));
    assert_eq!(logged(&world), 3, "an edit each");
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    run(&mut inspector, &mut world, Vec::new());
    assert_eq!(translation(&world), Some(DVec3::new(5.0, 7.0, 0.0)));
    // An angle's too, where X and Z turn about one axis, so each sets the whole rotation.
    let quarter = math::from_angles([0.0, math::to_radians(90.0), 0.0]);
    world.get_mut::<Transform>(entity).expect("alive").rotation = quarter;
    let at = beside(&texts, find_after(&texts, &["rotation", "X"]));
    run(&mut inspector, &mut world, click(Primary, at));
    run(&mut inspector, &mut world, Vec::new());
    for (typed, tabs) in [("5", 4), ("7", 0)] {
        let typed = vec![egui::Event::Text(typed.to_owned())];
        run(&mut inspector, &mut world, typed);
        for _ in 0..tabs {
            run(&mut inspector, &mut world, press(egui::Key::Tab));
            run(&mut inspector, &mut world, Vec::new());
        }
    }
    run(&mut inspector, &mut world, enter());
    let made = math::from_angles([5.0, 90.0, 7.0].map(math::to_radians));
    let rotation = world.get::<Transform>(entity).expect("alive").rotation;
    let off = rotation.angle_between(made);
    assert!(off < 1e-3, "{off} off");
    assert_eq!(logged(&world), 4, "an edit each");
}

/// Each angle of a rotation typed is one edit, and makes the rotation the panel shows. That holds
/// whichever of its angles the panel shows, and where X and Z turn about one axis.
#[test]
fn angles_typed_make_the_rotation_shown() {
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        time += 1.0;
        frame(inspector, world, &ctx, time, events).0
    };
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = run(&mut inspector, &mut world, Vec::new());
    }
    let mut angles = [0.0f32; 3];
    let mut edits = 0;
    for (axis, typed) in [
        (1, "170"),
        (1, "-120"),
        (0, "100"),
        (2, "130"),
        (2, "131"),
        (1, "20"),
        (0, "10"),
        // X and Z turn about one axis there.
        (1, "90"),
        (0, "45"),
        (2, "-60"),
        (0, "20"),
        (1, "60"),
    ] {
        let name = ["X", "Y", "Z"][axis];
        let at = beside(&texts, find_after(&texts, &["rotation", name]));
        run(&mut inspector, &mut world, click(Primary, at));
        run(&mut inspector, &mut world, Vec::new());
        for typed in typed.chars() {
            let typed = vec![egui::Event::Text(typed.to_string())];
            run(&mut inspector, &mut world, typed);
        }
        run(&mut inspector, &mut world, enter());
        run(&mut inspector, &mut world, Vec::new());
        angles[axis] = typed.parse().expect("a number");
        let made = math::from_angles(angles.map(math::to_radians));
        let rotation = world.get::<Transform>(entity).expect("alive").rotation;
        let off = rotation.angle_between(made);
        assert!(off < 1e-3, "{name} {typed} of {angles:?}: {off} off");
        edits += 1;
        assert_eq!(logged(&world), edits, "{name} {typed}: an edit");
    }
}

/// What [`in_window`]'s window gets and gives: its pass's time and events, and its texts.
#[derive(Default)]
struct Window {
    time: f64,
    events: Vec<egui::Event>,
    texts: Vec<Text>,
}

/// Runs `ctx`'s windows like the engine runs a torn-off panel's window.
///
/// Each window runs in its own pass inside the main window's pass, with its own input: the
/// returned `Window`'s.
fn in_window(ctx: &egui::Context) -> Rc<RefCell<Window>> {
    ctx.set_embed_viewports(false);
    let window = Rc::new(RefCell::new(Window::default()));
    let shared = window.clone();
    // The callback is the test thread's.
    egui::Context::set_immediate_viewport_renderer(move |ctx, viewport| {
        let egui::ImmediateViewport {
            ids,
            mut viewport_ui_cb,
            ..
        } = viewport;
        let input = {
            let mut window = shared.borrow_mut();
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 4000.0));
            let mut viewports = egui::ViewportIdMap::default();
            viewports.insert(ids.this, egui::ViewportInfo::default());
            egui::RawInput {
                viewport_id: ids.this,
                viewports,
                screen_rect: Some(screen),
                time: Some(window.time),
                events: mem::take(&mut window.events),
                ..egui::RawInput::default()
            }
        };
        let mut output = ctx.run_ui(input, |ui| viewport_ui_cb(ui));
        output.textures_delta.clear();
        shared.borrow_mut().texts = texts_in(&output.shapes);
    });
    window
}

/// Both panels draw in `window`; returns its texts and edit count.
fn window_frame(
    inspector: &mut Inspector,
    world: &mut World,
    ctx: &egui::Context,
    window: &RefCell<Window>,
    time: f64,
    events: Vec<egui::Event>,
) -> (Vec<Text>, usize) {
    *window.borrow_mut() = Window {
        time,
        events,
        texts: Vec::new(),
    };
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
    let input = egui::RawInput {
        screen_rect: Some(screen),
        time: Some(time),
        ..egui::RawInput::default()
    };
    let mut made = 0;
    let id = egui::ViewportId::from_hash_of("the panels' window");
    let mut output = ctx.run_ui(input, |root| {
        let mut pass = Pass::default();
        let builder = egui::ViewportBuilder::default();
        root.ctx().show_viewport_immediate(id, builder, |ui, _| {
            panels(inspector, world, ui, &mut pass);
        });
        pass.cues.read(root.ctx(), inspector.has_keys());
        made = pass.sets.len();
        make(inspector, world, pass);
    });
    output.textures_delta.clear();
    let texts = mem::take(&mut window.borrow_mut().texts);
    (texts, made)
}

#[test]
fn a_torn_off_inspector_keeps_its_drags_and_keys() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let window = in_window(&ctx);
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        time += 1.0;
        window_frame(inspector, world, &ctx, &window, time, events)
    };
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = run(&mut inspector, &mut world, Vec::new()).0;
    }
    let at = beside(&texts, find(&texts, "Everything", "weight"));
    let weight = |world: &World| world.get::<Everything>(entity).expect("everything").weight;
    let mut sets = 0;
    for events in slide(at) {
        sets += run(&mut inspector, &mut world, events).1;
    }
    let dragged = weight(&world);
    assert!(sets > 1 && dragged != 2.5, "{sets} sets, to {dragged}");
    assert_eq!(logged(&world), 1, "one edit");
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(weight(&world).to_bits(), 2.5f64.to_bits());
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, true));
    assert_eq!(weight(&world).to_bits(), dragged.to_bits());
}

#[test]
fn each_click_is_an_edit_and_a_text_field_keeps_its_keys() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        time += 1.0;
        frame(inspector, world, &ctx, time, events).0
    };
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = run(&mut inspector, &mut world, Vec::new());
    }
    let on = |world: &World| world.get::<Everything>(entity).expect("everything").on;
    // The checkbox has no text: find it in the column where its neighbor's field starts, whose
    // number is in its middle.
    let checkbox = egui::pos2(
        find(&texts, "count", "42").center().x - fields::NUMBER / 2.0 + 8.0,
        find(&texts, "Everything", "on").center().y,
    );
    run(&mut inspector, &mut world, click(Primary, checkbox));
    run(&mut inspector, &mut world, click(Primary, checkbox));
    assert!(on(&world));
    assert_eq!(logged(&world), 2);
    // With the Find field holding the keys, undo hits its text, not an edit.
    run(
        &mut inspector,
        &mut world,
        click(Primary, magnifier(&texts)),
    );
    let field = find_field(&run(&mut inspector, &mut world, Vec::new()));
    run(&mut inspector, &mut world, click(Primary, field));
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(logged(&world), 2);
    let away = click(Primary, egui::pos2(1500.0, 3900.0));
    run(&mut inspector, &mut world, away);
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(logged(&world), 1);
    assert!(!on(&world));
    // Still two edits: a press begins each.
    run(&mut inspector, &mut world, click(Primary, field));
    let weight = beside(&texts, find(&texts, "Everything", "weight"));
    for events in [slide(weight), slide(weight)].concat() {
        run(&mut inspector, &mut world, events);
    }
    assert_eq!(logged(&world), 3);
}

/// Runs a frame of only the open Edit and Entity menus' items, then the tick that makes the
/// clicked item's choice.
///
/// Returns the frame's texts.
fn menu(
    inspector: &mut Inspector,
    world: &mut World,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
) -> Vec<Text> {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 400.0));
    let input = egui::RawInput {
        screen_rect: Some(screen),
        time: Some(time),
        events,
        ..egui::RawInput::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        let mut pass = Pass {
            chosen: inspector.edit_menu(ui, &pending(inspector, world)),
            ..Pass::default()
        };
        inspector.entity_menu(world, ui, &mut pass.operations);
        pass.cues.read(ui.ctx(), inspector.has_keys());
        inspector.duplicate_picked(world, &mut pass);
        make(inspector, world, pass);
    });
    output.textures_delta.clear();
    texts_in(&output.shapes)
}

#[test]
fn the_edit_menu_names_its_steps_and_a_refused_one_says_why() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let picked = id(&world, entity);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(picked);
    let count = |world: &World| world.get::<Everything>(entity).expect("everything").count;
    let edit = Edit {
        component: "Everything".to_owned(),
        path: "count".to_owned(),
        value: Value::UInt(99),
    };
    inspector.set_now(&mut world, inspector.picked, edit);
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        time += 1.0;
        menu(inspector, world, &ctx, time, events)
    };
    let undo = format!("Undo set `Everything.count` of {picked}");
    let redo = format!("Redo set `Everything.count` of {picked}");
    let texts = run(&mut inspector, &mut world, Vec::new());
    for item in [undo.as_str(), "Redo"] {
        assert!(
            texts.iter().any(|(text, _)| text == item),
            "{item}: {texts:?}"
        );
    }
    run(
        &mut inspector,
        &mut world,
        click(Primary, find(&texts, &undo, &undo).center()),
    );
    assert_eq!(count(&world), 42);
    let texts = run(&mut inspector, &mut world, Vec::new());
    for item in ["Undo", redo.as_str()] {
        assert!(
            texts.iter().any(|(text, _)| text == item),
            "{item}: {texts:?}"
        );
    }
    run(
        &mut inspector,
        &mut world,
        click(Primary, find(&texts, &redo, &redo).center()),
    );
    assert_eq!(count(&world), 99);
    // With its entity gone, the edit can't be undone, and the Inspector panel says so.
    world.despawn(entity).expect("alive");
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(undoable(&world), None);
    let mut texts = Vec::new();
    for _ in 0..3 {
        time += 1.0;
        texts = frame(&mut inspector, &mut world, &ctx, time, Vec::new()).0;
    }
    let says = format!("can't undo set `Everything.count` of {picked}: ");
    let said = texts.iter().any(|(text, _)| text.starts_with(&says));
    assert!(said, "{texts:?}");
}

/// A world cleared, replaced or restored by a lower layer is another world.
///
/// - The Inspector's next update finds it, unpicks, closes every row, and forgets refusals and
///   what it sent.
/// - Undo names nothing, because the run's log of the author's edits belongs to the world.
/// - An answer to what it sent before shows nothing.
/// - Edits from then on are this world's.
#[test]
fn another_world_unpicks_and_drops_what_was_sent_to_the_one_before() {
    let ctx = crate::egui_context();
    let count = |value| Edit {
        component: "Everything".to_owned(),
        path: "count".to_owned(),
        value: Value::UInt(value),
    };
    let set = |value| Pass {
        sets: vec![count(value)],
        ..Pass::default()
    };
    let mut time = 0.0;
    for case in ["cleared", "replaced", "restored"] {
        let mut world = World::default();
        let [parent, child] = [(); 2].map(|()| world.spawn(everything()));
        world.set_parent(child, Some(parent)).expect("no cycle");
        let saved = world.save_scene(&[parent]).expect("saved");
        let snapshot = world.clone();
        let picked = id(&world, child);
        let mut inspector = Inspector::default();
        inspector.pick(picked);
        inspector.expanded.insert(id(&world, parent));
        make(&mut inspector, &mut world, set(7));
        time += 1.0;
        let texts = menu(&mut inspector, &mut world, &ctx, time, Vec::new());
        let undo = format!("Undo set `Everything.count` of {picked}");
        let named = texts.iter().any(|(text, _)| *text == undo);
        assert!(named, "{case}: {texts:?}");
        inspector.not_done = Some("can't undo it".to_owned());
        inspector.not_found = Some("no entity has ID 0123456789abcdef".to_owned());
        // A delete, then a set of a gesture: sent, and unanswered as a lockstep tick's would be.
        let delete = Pass {
            operations: vec![Command::Delete(vec![picked])],
            ..Pass::default()
        };
        send(&mut inspector, &world, delete);
        let held = Pass {
            cues: Cues {
                held: true,
                ..Cues::default()
            },
            ..set(9)
        };
        send(&mut inspector, &world, held);
        assert_eq!(inspector.sent.len(), 2, "{case}");
        let unanswered = RUN.with_borrow_mut(|(_, authored)| mem::take(&mut authored.edits));
        match case {
            "cleared" => world.clear(),
            "replaced" => {
                world.replace_scene(&saved).expect("replaced");
            }
            _ => world.clone_from(&snapshot),
        }
        update(&mut inspector, &world);
        assert_eq!(undoable(&world), None, "{case}");
        assert_eq!(inspector.picked, None, "{case}");
        assert!(inspector.expanded.is_empty(), "{case}");
        assert!(inspector.refusals.is_empty(), "{case}");
        assert_eq!(inspector.not_done, None, "{case}");
        assert_eq!(inspector.not_found, None, "{case}");
        assert!(
            inspector.sent.is_empty() && inspector.open.is_none(),
            "{case}"
        );
        // Their refusals, as of a cleared world, come to nothing.
        RUN.with_borrow_mut(|(_, authored)| {
            for (tag, _) in unanswered {
                let refused = gg_core::Error::new(gg_world::codes::ECS_NO_ENTITY, "gone");
                authored.done.push((tag, Err(refused)));
            }
        });
        update(&mut inspector, &world);
        assert_eq!(inspector.not_done, None, "{case}");
        assert!(inspector.refusals.is_empty(), "{case}");
        time += 1.0;
        let texts = menu(&mut inspector, &mut world, &ctx, time, Vec::new());
        let unnamed = texts.iter().any(|(text, _)| text == "Undo");
        assert!(unnamed, "{case}: {texts:?}");
        if case == "cleared" {
            assert_eq!(world.entities(None).expect("every entity").len(), 0);
            continue;
        }
        let entity = world.entity(picked).expect("given back");
        let counted = |world: &World| {
            let all = world.get::<Everything>(entity);
            all.expect("everything").count
        };
        inspector.pick(picked);
        make(&mut inspector, &mut world, set(10));
        assert_eq!(counted(&world), 10, "{case}");
        assert!(undoable(&world).is_some(), "{case}");
    }
}

/// A world that comes back finds its pick and open rows as they were.
///
/// A layer swaps a copy in to play, and swaps the world back to stop. The copy's pick and rows go.
/// So do an earlier world's, because an earlier world never returns.
#[test]
fn the_world_left_coming_back_finds_its_pick_and_rows() {
    let mut world = World::default();
    let [parent, child] = [(); 2].map(|()| world.spawn(everything()));
    world.set_parent(child, Some(parent)).expect("no cycle");
    let picked = id(&world, child);
    let mut inspector = Inspector::default();
    update(&mut inspector, &world);
    inspector.pick(picked);
    inspector.expanded.insert(id(&world, parent));
    let copy = world.clone();
    let mut left = mem::replace(&mut world, copy);
    update(&mut inspector, &world);
    assert_eq!(inspector.picked, None, "the copy's own");
    inspector.pick(picked);
    mem::swap(&mut world, &mut left);
    update(&mut inspector, &world);
    assert_eq!(inspector.picked, Some(picked));
    assert!(inspector.expanded.contains(&id(&world, parent)));
    // A cleared world is another for good: neither it nor the copy returns.
    world.clear();
    update(&mut inspector, &world);
    mem::swap(&mut world, &mut left);
    update(&mut inspector, &world);
    assert_eq!(inspector.picked, None);
}

/// A world that comes back through `restored` finds its pick and open rows as they were.
///
/// The tool API's `stop` brings back the world as edited this way, with no update between. The
/// world also finds them after another copy has played, and in a run whose edited world never
/// updated.
#[test]
fn the_world_left_coming_back_through_restored_finds_its_pick_and_rows() {
    let mut cx = Context::seeded(1);
    let world = cx.world_mut();
    let [parent, child] = [(); 2].map(|()| world.spawn(everything()));
    world.set_parent(child, Some(parent)).expect("no cycle");
    let [parent, picked] = [parent, child].map(|entity| id(world, entity));
    let mut inspector = Inspector::default();
    Layer::attach(&mut inspector, &mut cx);
    inspector.pick(picked);
    inspector.expanded.insert(parent);
    for play in 1..=2 {
        // A copy plays in the world's place, and the Inspector's next update finds the copy.
        let copy = cx.world().clone();
        let edited = mem::replace(cx.world_mut(), copy);
        Layer::update(&mut inspector, &mut cx, Duration::ZERO);
        assert_eq!(inspector.picked, None, "play {play}");
        inspector.pick(picked);
        *cx.world_mut() = edited;
        Layer::restored(&mut inspector, &mut cx);
        assert_eq!(inspector.picked, Some(picked), "play {play}");
        assert!(inspector.expanded.contains(&parent), "play {play}");
    }
    // A run restored from a snapshot starts stopped, so its edited world never updates. The world
    // is still picked and opened in after the Inspector attached or was restored.
    for start in ["attached", "restored"] {
        let mut inspector = Inspector::default();
        match start {
            "attached" => Layer::attach(&mut inspector, &mut cx),
            _ => Layer::restored(&mut inspector, &mut cx),
        }
        inspector.pick(picked);
        inspector.expanded.insert(parent);
        let copy = cx.world().clone();
        let edited = mem::replace(cx.world_mut(), copy);
        Layer::update(&mut inspector, &mut cx, Duration::ZERO);
        assert_eq!(inspector.picked, None, "{start}: the copy's own");
        *cx.world_mut() = edited;
        Layer::restored(&mut inspector, &mut cx);
        assert_eq!(inspector.picked, Some(picked), "{start}");
        assert!(inspector.expanded.contains(&parent), "{start}");
    }
}

/// With ticks rerun on a copy of the world (`--sync-test`), the Inspector's edits apply between
/// ticks.
///
/// The sets, undos and redos apply before the copy is taken. So the copy never parts from the
/// world: the world keeps its serial, and the Inspector keeps its pick.
#[test]
fn a_sync_tests_copy_takes_the_world_as_the_inspectors_edits_left_it() {
    let mut cx = Context::seeded(1);
    let entity = cx.world_mut().spawn(everything());
    let picked = id(cx.world(), entity);
    let mut stack = crate::layer::Stack::default();
    stack.push_overlay(Inspector::default());
    stack.sync_test();
    stack.attach(&mut cx).expect("loaded");
    let serial = cx.world().serial();
    let author = || AUTHOR.to_owned();
    let set = |gesture, count| edits::Edit::Amend {
        author: author(),
        gesture,
        operations: vec![Operation::Set {
            entity: picked,
            component: "Everything".into(),
            path: "count".to_owned(),
            value: Value::UInt(count),
        }],
    };
    let undo = || edits::Edit::Undo {
        author: author(),
        force: false,
    };
    let redo = edits::Edit::Redo {
        author: author(),
        force: false,
    };
    let ticks = [
        (set(1, 7), 7),
        (set(2, 8), 8),
        (undo(), 7),
        (undo(), 42),
        (redo, 7),
    ];
    for (number, (edit, count)) in (0..).zip(ticks) {
        let tag = cx.dev.authored.draw();
        cx.dev.authored.edits.push((tag, edit));
        stack.author(&mut cx);
        assert!(matches!(cx.dev.authored.done[..], [(done, Ok(_))] if done == tag));
        assert!(stack.tick(&mut cx, Tick { number }));
        assert!(
            !cx.exiting(),
            "tick {number}: the copy parted from the world"
        );
        let counted = cx.world().get::<Everything>(entity).expect("alive").count;
        assert_eq!(counted, count, "tick {number}");
    }
    assert_eq!(cx.world().serial(), serial);
    stack.detach(&mut cx);
    assert!(!stack.failed());
}

/// Every row of the tree, listed the naive way.
///
/// Each root comes first, then, if the root is open, each child's rows in turn.
fn flatten(world: &World, expanded: &HashSet<EntityId>) -> Vec<(EntityId, usize)> {
    fn rows(
        world: &World,
        expanded: &HashSet<EntityId>,
        (entity, depth): (Entity, usize),
        out: &mut Vec<(EntityId, usize)>,
    ) {
        out.push((id(world, entity), depth));
        if expanded.contains(&id(world, entity)) {
            for child in world.children(entity).expect("alive") {
                rows(world, expanded, (child, depth + 1), out);
            }
        }
    }
    let mut out = Vec::new();
    for root in world.roots() {
        rows(world, expanded, (root, 0), &mut out);
    }
    out
}

/// Makes `n` children of `parent`. Each is spawned as a root, then parented.
fn children_of(world: &mut World, parent: Entity, n: usize) -> Vec<Entity> {
    let made = (0..n).map(|_| {
        let child = world.spawn(Transform::IDENTITY);
        world.set_parent(child, Some(parent)).expect("no cycle");
        child
    });
    made.collect()
}

/// A page of the tree's rows matches the full listing wherever it starts.
///
/// The test covers:
///
/// - 50,000+ roots in several tables;
/// - open ones, open children among them;
/// - an open root without children;
/// - an open child under a closed parent, which adds no rows;
/// - an open entity despawned.
#[test]
fn the_tree_finds_a_page_as_a_listing_of_every_row_does() {
    let mut world = World::default();
    let plain: Vec<Entity> = (0..20_000)
        .map(|_| world.spawn(Transform::IDENTITY))
        .collect();
    let top = children_of(&mut world, plain[5], 4);
    let middle = children_of(&mut world, top[0], 3);
    let bottom = children_of(&mut world, middle[1], 2);
    let named: Vec<Entity> = (0..20_000)
        .map(|i| world.spawn((called(&i.to_string()), Transform::IDENTITY)))
        .collect();
    let sprites: Vec<Entity> = (0..10_000)
        .map(|_| world.spawn(Sprite::default()))
        .collect();
    let last = *sprites.last().expect("sprites");
    children_of(&mut world, named[100], 3);
    let closed = children_of(&mut world, named[200], 2);
    children_of(&mut world, closed[0], 2);
    children_of(&mut world, last, 2);
    let gone = world.spawn(Transform::IDENTITY);
    let gone_id = id(&world, gone);
    world.despawn(gone).expect("alive");
    let open = [
        plain[5], top[0], middle[1], named[7], named[100], closed[0], last,
    ];
    let mut expanded: HashSet<EntityId> = open.iter().map(|&entity| id(&world, entity)).collect();
    expanded.insert(gone_id);
    let tree = Tree::new(&world, &expanded);
    let flat = flatten(&world, &expanded);
    assert!(flat.len() > 50_000, "{}", flat.len());
    assert!(flat.contains(&(id(&world, bottom[1]), 3)));
    assert_eq!(tree.spans.len(), 4, "the roots open");
    assert_eq!(tree.len, flat.len());
    assert_eq!(tree.page(&world, 0..flat.len()), flat);
    // Pages from every 97th row, and from each row near an open root's.
    let mut starts: Vec<usize> = (0..flat.len()).step_by(97).collect();
    let mut before = 0;
    for &(at, n) in &tree.spans {
        let start = at + before;
        starts.extend(start.saturating_sub(2)..(start + n + 3).min(flat.len()));
        before += n;
    }
    for start in starts {
        let end = (start + 40).min(flat.len());
        assert_eq!(tree.page(&world, start..end), flat[start..end], "{start}");
    }
}

/// A frame scrolled thousands of rows down draws only the rows in view, as the tree lists them.
#[test]
fn a_frame_scrolled_over_thousands_of_roots_draws_the_rows_in_view() {
    let mut world = World::default();
    let roots: Vec<Entity> = (0..5000)
        .map(|i| world.spawn(called(&format!("root {i}"))))
        .collect();
    for i in 0..3 {
        let child = world.spawn(called(&format!("child {i}")));
        world.set_parent(child, Some(roots[130])).expect("no cycle");
    }
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.expanded.insert(id(&world, roots[130]));
    let flat = flatten(&world, &inspector.expanded);
    let rows: HashMap<String, usize> = flat
        .iter()
        .enumerate()
        .map(|(row, &(id, _))| (row_label(&world, id).text().to_owned(), row))
        .collect();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    run(&mut inspector, &mut world, Vec::new());
    // Scrolled like a trackpad, because egui doesn't smooth a trackpad's scroll.
    let wheel = |phase, y| egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, y),
        phase,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    };
    let scrolled = vec![
        egui::Event::PointerMoved(egui::pos2(200.0, 600.0)),
        wheel(egui::TouchPhase::Start, 0.0),
        wheel(egui::TouchPhase::Move, -2500.0),
    ];
    let texts = run(&mut inspector, &mut world, scrolled);
    let shown: Vec<usize> = texts
        .iter()
        .filter_map(|(text, _)| rows.get(text).copied())
        .collect();
    let first = *shown.first().expect("rows shown");
    assert!(first > 100 && shown.len() < 300, "{shown:?}");
    assert_eq!(shown, (first..first + shown.len()).collect::<Vec<_>>());
    assert!((131..134).all(|child| shown.contains(&child)), "{shown:?}");
}

/// The triangles of the arrows `shapes` draw.
fn arrows_in(shapes: &[egui::epaint::ClippedShape]) -> Vec<egui::Rect> {
    let painted = crate::testing::painted(shapes).into_iter();
    let arrows = painted.filter_map(|shape| match shape {
        egui::Shape::Path(path) if path.closed && path.points.len() == 3 => {
            Some(path.visual_bounding_rect())
        }
        _ => None,
    });
    arrows.collect()
}

/// Only rows of entities with children have arrows.
///
/// An arrow shows and hides the children's rows, indented under the parent's, rather than pick. A
/// list of the entities with a component has neither arrows nor indents.
#[test]
fn rows_with_children_alone_have_arrows() {
    let mut world = World::default();
    let [parent, child, lone] = ["parent", "child", "lone"].map(|name| world.spawn(called(name)));
    world.set_parent(child, Some(parent)).expect("no cycle");
    let [parent_row, child_row, lone_row] = [parent, child, lone].map(|e| row_text(&world, e));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let (mut texts, mut arrows) = (Vec::new(), Vec::new());
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            let (shapes, _) = frame_shapes(inspector, world, &ctx, time, events, true);
            (texts, arrows) = (texts_in(&shapes), arrows_in(&shapes));
        }
        (texts, arrows)
    };
    let arrow = |(texts, arrows): &(Vec<Text>, Vec<egui::Rect>), row: &str| {
        let label = find(texts, row, row);
        let on_row = |arrow: &&egui::Rect| {
            (arrow.center().y - label.center().y).abs() < 4.0 && arrow.max.x <= label.min.x
        };
        arrows.iter().find(on_row).copied()
    };
    let shows = |(texts, _): &(Vec<Text>, Vec<egui::Rect>), row: &str| {
        texts.iter().any(|(text, _)| text == row)
    };
    let drawn = run(&mut inspector, &mut world, Vec::new());
    assert!(arrow(&drawn, &lone_row).is_none());
    assert!(!shows(&drawn, &child_row));
    let open = arrow(&drawn, &parent_row)
        .expect("the parent's arrow")
        .center();
    let drawn = run(&mut inspector, &mut world, click(Primary, open));
    assert_eq!(inspector.picked, None);
    let (above, under) = (
        find(&drawn.0, &parent_row, &parent_row),
        find(&drawn.0, &child_row, &child_row),
    );
    assert!(under.min.x > above.min.x && under.min.y > above.max.y);
    assert!(arrow(&drawn, &child_row).is_none());
    let drawn = run(&mut inspector, &mut world, click(Primary, open));
    assert!(!shows(&drawn, &child_row));
    inspector.with = Some("Name".to_owned());
    let drawn = run(&mut inspector, &mut world, Vec::new());
    for row in [&parent_row, &child_row, &lone_row] {
        assert!(arrow(&drawn, row).is_none(), "{row}");
    }
    // Within a glyph's bearing.
    let lefts = [&parent_row, &child_row].map(|row| find(&drawn.0, row, row).min.x);
    assert!((lefts[0] - lefts[1]).abs() < 4.0, "{lefts:?}");
}

/// Where `name` shows in a menu, over everything else.
fn in_menu(ctx: &egui::Context, texts: &[Text], name: &str) -> egui::Pos2 {
    let over = |(text, rect): &&Text| {
        let layer = ctx.layer_id_at(rect.center());
        text == name && layer.is_some_and(|layer| layer.order == egui::Order::Foreground)
    };
    let found = texts.iter().find(over);
    found
        .unwrap_or_else(|| panic!("a menu shows {name}: {texts:?}"))
        .1
        .center()
}

/// A world with an empty entity's components registered, unlike a bare one.
fn creating() -> World {
    let mut world = World::default();
    world.register::<Name>().expect("registered");
    world.register::<Transform>().expect("registered");
    world
}

/// The Entities panel's context menus create and delete entities.
///
/// A secondary click opens each menu, and egui sizes it in a frame of its own.
///
/// - Below the rows: make a root.
/// - On a row: make a child of its entity, duplicate it or delete it, descendants included.
///
/// Each choice is made at the next tick. The tick picks what a create made, or the copy, and shows
/// its row. Each choice is undone. The creates and the delete are redone.
#[test]
fn context_menus_create_and_delete_entities() {
    let mut world = creating();
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let clock = Cell::new(0.0);
    let now = || {
        clock.set(clock.get() + 1.0);
        clock.get()
    };
    let run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            texts = frame(inspector, world, &ctx, now(), events).0;
        }
        texts
    };
    let alive = |world: &World| world.entities(None).expect("every entity").len();
    let rows = |texts: &[Text]| {
        let rows = texts
            .iter()
            .filter(|(text, rect)| text == "Empty Entity" && rect.max.x < 800.0);
        let mut rows: Vec<egui::Rect> = rows.map(|(_, rect)| *rect).collect();
        rows.sort_by(|a, b| a.min.y.total_cmp(&b.min.y));
        rows
    };
    let choose = |inspector: &mut Inspector, world: &mut World, at: egui::Pos2, item: &str| {
        let texts = run(inspector, world, click(Secondary, at));
        let item = in_menu(&ctx, &texts, item);
        run(inspector, world, click(Primary, item))
    };
    run(&mut inspector, &mut world, Vec::new());
    let below = egui::pos2(200.0, 3000.0);
    let texts = run(&mut inspector, &mut world, click(Secondary, below));
    let item = in_menu(&ctx, &texts, "Create Empty Entity");
    let clicked = click(Primary, item);
    frame_ticking(&mut inspector, &mut world, &ctx, now(), clicked, false);
    assert_eq!(alive(&world), 0, "made at the next tick");
    apply(&mut inspector, &mut world);
    let root = world.roots().next().expect("a root");
    assert_eq!(inspector.picked, Some(id(&world, root)));
    assert_eq!(world.get::<Name>(root), Some(&called("Empty Entity")));
    assert_eq!(world.get::<Transform>(root), Some(&Transform::IDENTITY));
    let mut parent = root;
    let mut made = Vec::new();
    for depth in 0..2 {
        let texts = run(&mut inspector, &mut world, Vec::new());
        let at = rows(&texts)[depth].center();
        let texts = choose(&mut inspector, &mut world, at, "Create Empty Child");
        let child = world
            .children(parent)
            .expect("alive")
            .next()
            .expect("a child");
        assert_eq!(inspector.picked, Some(id(&world, child)));
        let shown = rows(&texts);
        let (above, under) = (shown[depth], shown[depth + 1]);
        assert!(
            under.min.y > above.max.y && under.min.x > above.min.x,
            "{shown:?}"
        );
        made.push(id(&world, child));
        parent = child;
    }
    let (undo, redo) = (shortcut(egui::Key::Z, false), shortcut(egui::Key::Z, true));
    let texts = run(&mut inspector, &mut world, Vec::new());
    let at = rows(&texts)[0].center();
    choose(&mut inspector, &mut world, at, "Duplicate Entity");
    assert_eq!(alive(&world), 6);
    let copy = world.roots().find(|&other| other != root).expect("a copy");
    assert_eq!(inspector.picked, Some(id(&world, copy)));
    run(&mut inspector, &mut world, undo.clone());
    assert_eq!(alive(&world), 3);
    inspector.pick(made[1]);
    // The pick stays on what's gone.
    let texts = run(&mut inspector, &mut world, Vec::new());
    let at = rows(&texts)[0].center();
    let texts = choose(&mut inspector, &mut world, at, "Delete Entity");
    assert_eq!(alive(&world), 0);
    assert_eq!(inspector.picked, Some(made[1]));
    let despawned = format!("Entity {} was despawned", made[1]);
    assert!(
        texts.iter().any(|(text, _)| *text == despawned),
        "{texts:?}"
    );
    run(&mut inspector, &mut world, undo.clone());
    assert_eq!(alive(&world), 3);
    assert!(made.iter().all(|&made| world.entity(made).is_some()));
    for (keys, expected) in [
        (&undo, 2),
        (&undo, 1),
        (&undo, 0),
        (&redo, 1),
        (&redo, 2),
        (&redo, 3),
        (&redo, 0),
    ] {
        run(&mut inspector, &mut world, keys.clone());
        assert_eq!(alive(&world), expected);
    }
}

/// A context menu left open acts on the entity it opened on.
///
/// This holds though the entity's row moves and another entity's row takes its place.
#[test]
fn a_context_menu_acts_on_its_entity_as_its_row_moves() {
    let mut world = World::default();
    let [a, b, c] = ["a", "b", "c"].map(|name| world.spawn((called(name), Transform::IDENTITY)));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let row = |world: &World, entity| row_text(world, entity);
    let texts = run(&mut inspector, &mut world, Vec::new());
    let first = find(&texts, &row(&world, a), &row(&world, a));
    run(&mut inspector, &mut world, click(Secondary, first.center()));
    // Moves `a` to the end of another table. The last of its own table takes its row.
    world.insert(a, Sprite::default()).expect("alive");
    let texts = run(&mut inspector, &mut world, Vec::new());
    let moved_in = find(&texts, &row(&world, c), &row(&world, c));
    assert!(
        (moved_in.center().y - first.center().y).abs() < 4.0,
        "{texts:?}"
    );
    let item = in_menu(&ctx, &texts, "Delete Entity");
    run(&mut inspector, &mut world, click(Primary, item));
    assert!(!world.contains(a));
    assert!(world.contains(b) && world.contains(c));
}

/// The Entity menu makes a root.
///
/// While the picked entity is alive, the menu makes a child of it, duplicates it (like Ctrl+D)
/// picking the copy, and deletes it. A despawned pick is unpicked.
#[test]
fn the_entity_menu_creates_duplicates_deletes_and_unpicks() {
    let mut world = creating();
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    // Only one settling frame, because egui finds a click among the last frame's widgets.
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new()] {
            time += 1.0;
            texts = menu(inspector, world, &ctx, time, events);
        }
        texts
    };
    let texts = run(&mut inspector, &mut world, Vec::new());
    let item = |name: &str| click(Primary, find(&texts, name, name).center());
    // Without a pick, only Create Empty acts.
    let duplicate = shortcut(egui::Key::D, false);
    run(&mut inspector, &mut world, duplicate.clone());
    for name in ["Create Empty Child", "Duplicate", "Delete", "Unpick"] {
        run(&mut inspector, &mut world, item(name));
    }
    assert_eq!(world.entities(None).expect("every entity").len(), 0);
    run(&mut inspector, &mut world, item("Create Empty"));
    let root = world.roots().next().expect("a root");
    assert_eq!(inspector.picked, Some(id(&world, root)));
    run(&mut inspector, &mut world, item("Create Empty Child"));
    let child = world
        .children(root)
        .expect("alive")
        .next()
        .expect("a child");
    let child_id = id(&world, child);
    assert_eq!(inspector.picked, Some(child_id));
    assert!(inspector.expanded.contains(&id(&world, root)));
    // Each copy is the root's last child, and picked. The second copies the first.
    for events in [item("Duplicate"), duplicate] {
        run(&mut inspector, &mut world, events);
        let children: Vec<Entity> = world.children(root).expect("alive").collect();
        let &copy = children.last().expect("a copy");
        assert_eq!(inspector.picked, Some(id(&world, copy)));
        assert_eq!(world.get::<Name>(copy), Some(&called("Empty Entity")));
    }
    assert_eq!(world.children(root).expect("alive").count(), 3);
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(world.children(root).expect("alive").count(), 2, "undone");
    // Drawn picked first, because Delete must be enabled in the frame before the click.
    inspector.pick(child_id);
    run(&mut inspector, &mut world, Vec::new());
    run(&mut inspector, &mut world, item("Delete"));
    assert!(!world.contains(child));
    // Still picked, for an undo to bring it back. A despawned pick unpicks too.
    assert_eq!(inspector.picked, Some(child_id));
    run(&mut inspector, &mut world, item("Unpick"));
    assert_eq!(inspector.picked, None);
}

/// A click below the rows unpicks, forgetting the picked entity's refusals.
#[test]
fn a_click_below_the_rows_unpicks() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let refused = Edit {
        component: "Everything".to_owned(),
        path: "count".to_owned(),
        value: Value::UInt(200),
    };
    inspector.set_now(&mut world, inspector.picked, refused);
    let mut texts = Vec::new();
    let below = click(Primary, egui::pos2(200.0, 3000.0));
    for (time, events) in [Vec::new(), below, Vec::new(), Vec::new()]
        .into_iter()
        .enumerate()
    {
        texts = frame(&mut inspector, &mut world, &ctx, time as f64, events).0;
    }
    assert_eq!(inspector.picked, None);
    assert!(inspector.refusals.is_empty());
    let nothing = "Nothing picked: pick an entity in the Entities panel";
    assert!(texts.iter().any(|(text, _)| text == nothing), "{texts:?}");
}

/// A click across a row, well right of its label, picks its entity.
///
/// This holds in the tree and in the component list. Each row is a line tall, as paging assumes,
/// even with a label wider than the panel.
#[test]
fn a_click_across_a_row_picks_its_entity() {
    let mut world = World::default();
    let long = "long ".repeat(40);
    let [a, b, c] = ["a", long.as_str(), "c"].map(|name| world.spawn(called(name)));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let spacing = ctx.global_style().spacing.clone();
    let line = spacing.interact_size.y + spacing.item_spacing.y;
    for with in [None, Some("Name")] {
        inspector.with = with.map(str::to_owned);
        let texts = run(&mut inspector, &mut world, Vec::new());
        let row = |entity| {
            let label = row_text(&world, entity);
            find(&texts, &label, &label)
        };
        let rows = [a, b, c].map(row);
        let wide = rows[1];
        assert!(wide.width() > 800.0 && wide.height() < line, "{wide:?}");
        // Neighbors' texts end two lines apart, because none hangs below the line like the g of
        // "long".
        let apart = rows[2].max.y - rows[0].max.y;
        assert!((apart - 2.0 * line).abs() < 1.0, "{with:?}: {apart}");
        for (entity, label) in [(c, rows[2]), (a, rows[0])] {
            let at = egui::pos2(790.0, label.center().y);
            assert!(at.x > label.max.x + 400.0, "{label:?}");
            run(&mut inspector, &mut world, click(Primary, at));
            assert_eq!(inspector.picked, Some(id(&world, entity)), "{with:?}");
        }
    }
}

/// An entity found by its ID shows its row: the rows above it open.
#[test]
fn finding_an_entity_opens_the_rows_above_it() {
    let mut world = World::default();
    let [top, middle, bottom] = ["top", "middle", "bottom"].map(|name| world.spawn(called(name)));
    world.set_parent(middle, Some(top)).expect("no cycle");
    world.set_parent(bottom, Some(middle)).expect("no cycle");
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let found = row_text(&world, bottom);
    let texts = run(&mut inspector, &mut world, Vec::new());
    assert!(!texts.iter().any(|(text, _)| *text == found));
    let texts = run(
        &mut inspector,
        &mut world,
        click(Primary, magnifier(&texts)),
    );
    let field = find_field(&texts);
    run(&mut inspector, &mut world, click(Primary, field));
    let typed = vec![egui::Event::Text(id(&world, bottom).to_string())];
    run(&mut inspector, &mut world, typed);
    let texts = run(&mut inspector, &mut world, enter());
    assert_eq!(inspector.picked, Some(id(&world, bottom)));
    let open: HashSet<EntityId> = [top, middle].map(|entity| id(&world, entity)).into();
    assert_eq!(inspector.expanded, open);
    assert!(texts.iter().any(|(text, _)| *text == found), "{texts:?}");
}

/// `key` pressed without modifiers.
fn press(key: egui::Key) -> Vec<egui::Event> {
    vec![egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]
}

/// Where the text `name` is drawn in the Entities panel, the screen's left half.
fn in_entities(texts: &[Text], name: &str) -> egui::Rect {
    let found = texts
        .iter()
        .find(|(text, rect)| text == name && rect.max.x < 800.0);
    found.unwrap_or_else(|| panic!("no {name}: {texts:?}")).1
}

/// How far left of a header text button's text the preceding glyph button's middle is.
///
/// In egui's default spacing it is the sum of the text button's padding (8 points), the widget gap
/// (8), and half the glyph button (10). The glyph button is square, as tall as a text's.
const GLYPH_BEFORE: f32 = 26.0;

/// Where the Entities panel's magnifier is: at the start of the header, before the component
/// filter.
///
/// The magnifier opens the panel's Find field.
fn magnifier(texts: &[Text]) -> egui::Pos2 {
    let filter = in_entities(texts, "All");
    egui::pos2(filter.min.x - GLYPH_BEFORE, filter.center().y)
}

/// Where the Find field is, once the magnifier has opened it, while its hint shows.
fn find_field(texts: &[Text]) -> egui::Pos2 {
    in_entities(texts, "ID or name").center()
}

/// - The Find field matches part of a name, ignoring case. Each Enter finds the next match,
///   wrapping, and opens the rows above it.
/// - The field says so when no name matches and the text isn't an ID.
/// - The magnifier opens the field in place of the rest of the header. × closes it, emptied.
#[test]
fn the_find_field_finds_the_next_entity_whose_name_has_whats_typed() {
    let mut world = World::default();
    let [first, rock, second] = ["Lamp A", "rock", "lamp b"].map(|name| world.spawn(called(name)));
    world.set_parent(second, Some(rock)).expect("no cycle");
    let [first, rock, second] = [first, rock, second].map(|entity| id(&world, entity));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let texts = run(&mut inspector, &mut world, Vec::new());
    let texts = run(
        &mut inspector,
        &mut world,
        click(Primary, magnifier(&texts)),
    );
    let filter = |(text, rect): &Text| text == "All" && rect.max.x < 800.0;
    assert!(!texts.iter().any(filter), "covered: {texts:?}");
    let field = find_field(&texts);
    // Once open, the field has the keys.
    run(
        &mut inspector,
        &mut world,
        vec![egui::Event::Text("LAMP".to_owned())],
    );
    for expected in [first, second, first] {
        run(&mut inspector, &mut world, enter());
        assert_eq!(inspector.picked, Some(expected));
        run(&mut inspector, &mut world, click(Primary, field));
    }
    assert!(inspector.expanded.contains(&rock), "found under it before");
    inspector.find.clear();
    run(
        &mut inspector,
        &mut world,
        vec![egui::Event::Text("zzz".to_owned())],
    );
    let texts = run(&mut inspector, &mut world, enter());
    assert_eq!(inspector.picked, Some(first), "kept");
    let says = |(text, _): &Text| text.starts_with("no entity's name has `zzz`, and `zzz` isn't");
    assert!(texts.iter().any(says), "{texts:?}");
    let close = in_entities(&texts, "×").center();
    let texts = run(&mut inspector, &mut world, click(Primary, close));
    assert!(!inspector.finding && inspector.find.is_empty());
    assert!(!texts.iter().any(says), "{texts:?}");
    in_entities(&texts, "All");
}

/// F2 (while the panel has the keys) and a row's Rename rename the row's entity in its row.
///
/// Typing replaces the selected name. Enter applies it at the next tick, as a set or an add, and an
/// undo takes it back. Escape leaves the name as it was.
#[test]
fn f2_and_a_rows_rename_name_its_entity_in_its_row() {
    let mut world = creating();
    let named = world.spawn((called("a"), Transform::IDENTITY));
    let nameless = world.spawn(Transform::IDENTITY);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let typed = |text: &str| vec![egui::Event::Text(text.to_owned())];
    let texts = run(&mut inspector, &mut world, Vec::new());
    run(
        &mut inspector,
        &mut world,
        click(Primary, in_entities(&texts, "a").center()),
    );
    assert_eq!(inspector.picked, Some(id(&world, named)));
    for (left, name) in [(press(egui::Key::Escape), "a"), (enter(), "Apple")] {
        run(&mut inspector, &mut world, press(egui::Key::F2));
        run(&mut inspector, &mut world, typed("Apple"));
        let texts = run(&mut inspector, &mut world, left);
        assert_eq!(world.get::<Name>(named), Some(&called(name)));
        in_entities(&texts, name);
    }
    let texts = run(&mut inspector, &mut world, Vec::new());
    let row = in_entities(&texts, "Entity").center();
    let texts = run(&mut inspector, &mut world, click(Secondary, row));
    let item = in_menu(&ctx, &texts, "Rename");
    run(&mut inspector, &mut world, click(Primary, item));
    assert_eq!(inspector.picked, Some(id(&world, nameless)));
    run(&mut inspector, &mut world, typed("Bee"));
    run(&mut inspector, &mut world, enter());
    assert_eq!(world.get::<Name>(nameless), Some(&called("Bee")));
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(world.get::<Name>(nameless), None, "undone");
}

/// - While the panel has the keys, Delete deletes the picked entity and F asks the link to frame
///   it. The panel has the keys from a press in it until a press elsewhere.
/// - A double click on a row frames and picks its entity. So does the row's menu's Frame in View,
///   which shows once a layer takes frames.
/// - The row's menu's Copy ID copies its entity's ID.
#[test]
fn the_panels_keys_its_double_clicks_and_its_menus_delete_and_frame() {
    let mut world = World::default();
    let [a, b, c] = ["a", "b", "c"].map(|name| world.spawn(called(name)));
    let [a_id, b_id, c_id] = [a, b, c].map(|entity| id(&world, entity));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let link = inspector.link();
    let clock = Cell::new(0.0);
    let now = || {
        clock.set(clock.get() + 1.0);
        clock.get()
    };
    let run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            texts = frame(inspector, world, &ctx, now(), events).0;
        }
        texts
    };
    let row = |texts: &[Text], name| in_entities(texts, name).center();
    let texts = run(&mut inspector, &mut world, Vec::new());
    let menu = run(
        &mut inspector,
        &mut world,
        click(Secondary, row(&texts, "c")),
    );
    assert!(
        !menu.iter().any(|(text, _)| text == "Frame in View"),
        "{menu:?}"
    );
    run(&mut inspector, &mut world, press(egui::Key::Escape));
    // A press in the panel gives it the keys.
    run(&mut inspector, &mut world, click(Primary, row(&texts, "a")));
    run(&mut inspector, &mut world, press(egui::Key::Delete));
    assert!(!world.contains(a));
    // A press elsewhere, in the Inspector panel, takes them.
    let texts = run(&mut inspector, &mut world, click(Primary, row(&texts, "b")));
    run(
        &mut inspector,
        &mut world,
        click(Primary, egui::pos2(1200.0, 3000.0)),
    );
    run(&mut inspector, &mut world, press(egui::Key::Delete));
    run(&mut inspector, &mut world, press(egui::Key::F));
    assert!(world.contains(b));
    assert_eq!(link.framed(), None);
    run(&mut inspector, &mut world, click(Primary, row(&texts, "b")));
    run(&mut inspector, &mut world, press(egui::Key::F));
    assert_eq!(link.framed(), Some(b_id));
    assert_eq!(link.framed(), None, "taken");
    let twice = [
        click(Primary, row(&texts, "c")),
        click(Primary, row(&texts, "c")),
    ]
    .concat();
    run(&mut inspector, &mut world, twice);
    assert_eq!((inspector.picked, link.framed()), (Some(c_id), Some(c_id)));
    // Frame in View shows once a layer takes frames, and one has.
    inspector.pick(b_id);
    let menu = run(
        &mut inspector,
        &mut world,
        click(Secondary, row(&texts, "c")),
    );
    run(
        &mut inspector,
        &mut world,
        click(Primary, in_menu(&ctx, &menu, "Frame in View")),
    );
    assert_eq!((inspector.picked, link.framed()), (Some(c_id), Some(c_id)));
    let menu = run(
        &mut inspector,
        &mut world,
        click(Secondary, row(&texts, "c")),
    );
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 4000.0));
    let input = egui::RawInput {
        screen_rect: Some(screen),
        time: Some(now()),
        events: click(Primary, in_menu(&ctx, &menu, "Copy ID")),
        ..egui::RawInput::default()
    };
    let output = ctx.run_ui(input, |ui| {
        panels(&mut inspector, &world, ui, &mut Pass::default());
    });
    let copy = egui::OutputCommand::CopyText(c_id.to_string());
    let commands = output.platform_output.commands;
    assert!(commands.contains(&copy), "{commands:?}");
    assert_ne!(a_id, c_id);
}

/// - Ctrl-click (Cmd on macOS) adds a row's entity to the picks as the active one. On a picked
///   row it takes the entity out, and the previous pick becomes active.
/// - Shift-click picks the rows from the active one's to the clicked one.
/// - The Inspector panel says how many are picked.
/// - Delete deletes them all. A picked row's Duplicate Entity copies them all and picks the
///   copies. Each is one edit and one undo. A pick under another pick goes with it.
#[test]
fn clicks_with_ctrl_and_shift_pick_several_which_delete_and_copy_as_one_edit() {
    let mut world = World::default();
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| world.spawn(called(name)));
    world.set_parent(d, Some(c)).expect("no cycle");
    let ids = [a, b, c, d].map(|entity| id(&world, entity));
    let [a_id, _, c_id, _] = ids;
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.expanded.insert(c_id);
    let mut time = 0.0;
    // `modifiers` are held for the first frame and let go for the last.
    let mut run = |inspector: &mut Inspector, world: &mut World, events: Vec<_>, modifiers| {
        let mut texts = Vec::new();
        let held = [egui::Event::ModifiersChanged(modifiers)]
            .into_iter()
            .chain(events);
        let frames = [held.collect(), Vec::new()];
        let let_go = [vec![egui::Event::ModifiersChanged(Modifiers::NONE)]];
        for events in frames.into_iter().chain(let_go) {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let held = |modifiers, at| {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: Primary,
            pressed,
            modifiers,
        };
        vec![egui::Event::PointerMoved(at), button(true), button(false)]
    };
    let picks = |inspector: &Inspector| inspector.picks().collect::<Vec<_>>();
    let texts = run(&mut inspector, &mut world, Vec::new(), Modifiers::NONE);
    let row = |name| in_entities(&texts, name).center();
    let none = Modifiers::NONE;
    run(&mut inspector, &mut world, held(none, row("a")), none);
    let ctrl = Modifiers::COMMAND;
    run(&mut inspector, &mut world, held(ctrl, row("c")), ctrl);
    assert_eq!(
        (picks(&inspector), inspector.picked),
        (vec![a_id, c_id], Some(c_id))
    );
    run(&mut inspector, &mut world, held(ctrl, row("c")), ctrl);
    assert_eq!(
        (picks(&inspector), inspector.picked),
        (vec![a_id], Some(a_id)),
        "the active one taken out, the one before it active"
    );
    let shift = Modifiers::SHIFT;
    let texts = run(&mut inspector, &mut world, held(shift, row("d")), shift);
    assert_eq!(picks(&inspector), ids, "the rows from a's to d's");
    let said = "4 entities picked: the last one picked is below";
    assert!(texts.iter().any(|(text, _)| text == said), "{texts:?}");
    // The clicks gave the panel the keys. d, a pick under c, goes with c.
    run(&mut inspector, &mut world, press(egui::Key::Delete), none);
    assert!([a, b, c, d].iter().all(|&entity| !world.contains(entity)));
    run(
        &mut inspector,
        &mut world,
        shortcut(egui::Key::Z, false),
        none,
    );
    assert!(
        [a, b, c, d].iter().all(|&entity| world.contains(entity)),
        "one edit"
    );
    let menu = run(&mut inspector, &mut world, click(Secondary, row("a")), none);
    let duplicate = in_menu(&ctx, &menu, "Duplicate Entity");
    run(&mut inspector, &mut world, click(Primary, duplicate), none);
    let roots: Vec<Entity> = world.roots().collect();
    assert_eq!(roots.len(), 6, "a copy of each root picked, d's under c's");
    let copies: Vec<EntityId> = roots[3..].iter().map(|&copy| id(&world, copy)).collect();
    assert_eq!(picks(&inspector), copies, "the copies picked");
    assert_eq!(inspector.picked, Some(copies[2]), "c's copy active");
    assert_eq!(
        world.children(roots[5]).expect("alive").count(),
        1,
        "d's copy"
    );
    run(
        &mut inspector,
        &mut world,
        shortcut(egui::Key::Z, false),
        none,
    );
    assert_eq!(world.roots().count(), 3, "one edit");
    assert_eq!([a, b, c, d].map(|entity| id(&world, entity)), ids);
    assert_eq!(world.parent(d).expect("alive"), Some(c));
    assert_eq!(world.entities(None).expect("every entity").len(), 4);
}

/// A row dragged and dropped moves its entity in the tree.
///
/// - Onto another row: its entity becomes that row's entity's last child, and that row opens.
/// - Onto the space below the rows: a root.
/// - Onto one of its descendants: nothing.
#[test]
fn a_row_dragged_onto_another_makes_its_entity_that_ones_child() {
    let mut world = World::default();
    let [a, b] = ["a", "b"].map(|name| world.spawn(called(name)));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let clock = Cell::new(0.0);
    let run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            clock.set(clock.get() + 1.0);
            texts = frame(inspector, world, &ctx, clock.get(), events).0;
        }
        texts
    };
    let drop = |inspector: &mut Inspector, world: &mut World, from, to| {
        let mut texts = Vec::new();
        for events in drag(from, to) {
            texts = run(inspector, world, events);
        }
        texts
    };
    let row = |texts: &[Text], name| in_entities(texts, name).center();
    let parent = |world: &World, entity| world.parent(entity).expect("alive");
    let texts = run(&mut inspector, &mut world, Vec::new());
    let texts = drop(
        &mut inspector,
        &mut world,
        row(&texts, "b"),
        row(&texts, "a"),
    );
    assert_eq!(parent(&world, b), Some(a));
    assert!(inspector.expanded.contains(&id(&world, a)));
    let texts = drop(
        &mut inspector,
        &mut world,
        row(&texts, "a"),
        row(&texts, "b"),
    );
    assert_eq!((parent(&world, a), parent(&world, b)), (None, Some(a)));
    let below = egui::pos2(200.0, 3000.0);
    drop(&mut inspector, &mut world, row(&texts, "b"), below);
    assert_eq!(parent(&world, b), None);
}

/// The + menu creates an empty root, or an empty child of the entity picked, and picks it.
///
/// The menu's Collapse All hides the rows under every root.
#[test]
fn the_plus_menu_creates_and_collapse_all_hides_every_roots_rows() {
    let mut world = creating();
    let top = world.spawn((called("top"), Transform::IDENTITY));
    let kid = world.spawn((called("kid"), Transform::IDENTITY));
    world.set_parent(kid, Some(top)).expect("no cycle");
    let top_id = id(&world, top);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.expanded.insert(top_id);
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let texts = run(&mut inspector, &mut world, Vec::new());
    in_entities(&texts, "kid");
    let plus = in_entities(&texts, "+");
    let collapse = egui::pos2(plus.min.x - GLYPH_BEFORE, plus.center().y);
    let texts = run(&mut inspector, &mut world, click(Primary, collapse));
    assert!(inspector.expanded.is_empty());
    assert!(!texts.iter().any(|(text, _)| text == "kid"), "{texts:?}");
    let plus = in_entities(&texts, "+").center();
    for (item, parent) in [
        ("Create Empty Entity", None),
        ("Create Empty Child", Some(top)),
    ] {
        if parent.is_some() {
            inspector.pick(top_id);
        }
        let menu = run(&mut inspector, &mut world, click(Primary, plus));
        run(
            &mut inspector,
            &mut world,
            click(Primary, in_menu(&ctx, &menu, item)),
        );
        let made = inspector
            .picked
            .and_then(|made| world.entity(made))
            .expect("made");
        assert_eq!(world.get::<Name>(made), Some(&called("Empty Entity")));
        assert_eq!(world.parent(made).expect("alive"), parent);
    }
}

/// A component that follows an entity. It holds the entity's handle, which has no default.
#[derive(Clone, Component)]
struct Follower(Entity);

/// Opaque as a whole, like a mesh's draw: no value makes one.
#[derive(Clone, Component)]
#[reflect(opaque)]
struct Sealed;

/// The Add Component menu lists the types the picked entity can be given, in registration order.
///
/// It doesn't list the types the entity has, a parent, or types opaque as a whole. A pick is added
/// at the next tick as its type's default, and undo removes it. A type without a default shows
/// disabled, says why on hover, and adds nothing.
#[test]
fn add_component_adds_a_types_default() {
    let mut world = creating();
    world.register::<Camera>().expect("registered");
    let entity = world.spawn(Transform::IDENTITY);
    world.spawn(Follower(entity));
    world.spawn(Sealed);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    // Two settling frames, because a popup draws unseen in its first frame.
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let texts = run(&mut inspector, &mut world, Vec::new());
    let open = click(
        Primary,
        find(&texts, "Add Component", "Add Component").center(),
    );
    let texts = run(&mut inspector, &mut world, open.clone());
    let over = |(_, rect): &&Text| {
        let layer = ctx.layer_id_at(rect.center());
        layer.is_some_and(|layer| layer.order == egui::Order::Foreground)
    };
    let items: Vec<&str> = texts
        .iter()
        .filter(over)
        .map(|(text, _)| text.as_str())
        .collect();
    assert_eq!(items, ["Name", "Camera", "Follower"]);
    let follower = in_menu(&ctx, &texts, "Follower");
    let hovered = run(
        &mut inspector,
        &mut world,
        vec![egui::Event::PointerMoved(follower)],
    );
    let why = "can't make a default `Follower.0`: an entity has no default";
    let said = hovered.iter().any(|(text, _)| text.starts_with(why));
    assert!(said, "{hovered:?}");
    run(&mut inspector, &mut world, click(Primary, follower));
    assert!(world.get::<Follower>(entity).is_none());
    let texts = run(&mut inspector, &mut world, open);
    let camera = click(Primary, in_menu(&ctx, &texts, "Camera"));
    run(&mut inspector, &mut world, camera);
    let made = Camera {
        projection: Projection::Orthographic {
            height: 10.0,
            near: -1.0,
            far: 1.0,
        },
        primary: false,
    };
    assert_eq!(world.get::<Camera>(entity), Some(&made));
    assert_eq!(logged(&world), 1);
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(world.get::<Camera>(entity), None);
}

/// The menu beside a component's header removes the component at the next tick.
///
/// Undo gives it back. A parent, which the world gives, has no menu.
#[test]
fn a_components_menu_removes_it() {
    let mut world = World::default();
    let parent = world.spawn(Transform::IDENTITY);
    let color = Vec4::new(0.5, 0.25, 1.0, 1.0);
    let sprite = Sprite {
        color,
        ..Sprite::default()
    };
    let entity = world.spawn((Transform::IDENTITY, sprite));
    world.set_parent(entity, Some(parent)).expect("no cycle");
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events, tick| {
        let mut shapes = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            shapes = frame_shapes(inspector, world, &ctx, time, events, tick).0;
        }
        (texts_in(&shapes), find_menus(&shapes))
    };
    let (texts, menus) = run(&mut inspector, &mut world, Vec::new(), true);
    assert_eq!(menus.len(), 2, "{menus:?}");
    let (button, _) = menu_on(&menus, find(&texts, "Sprite", "Sprite"));
    let menu = click(Primary, button.center());
    let (texts, _) = run(&mut inspector, &mut world, menu, true);
    let remove = click(Primary, in_menu(&ctx, &texts, "Remove Component"));
    let (texts, _) = run(&mut inspector, &mut world, remove, false);
    assert!(!texts.iter().any(|(text, _)| text == "Sprite"), "{texts:?}");
    assert!(
        world.get::<Sprite>(entity).is_some(),
        "removed at the next tick"
    );
    apply(&mut inspector, &mut world);
    assert!(world.get::<Sprite>(entity).is_none());
    run(
        &mut inspector,
        &mut world,
        shortcut(egui::Key::Z, false),
        true,
    );
    let back = world.get::<Sprite>(entity).map(|sprite| sprite.color);
    assert_eq!(back, Some(color));
}

/// A component's header is framed, as wide as the Inspector panel.
///
/// A click on the header, at any distance right of its name, closes and opens it. The header's
/// menu sits over the right end, with its dots mid-button. The menu opens from its button without
/// toggling the header.
#[test]
fn a_header_spans_its_panel_under_its_menu() {
    let mut world = World::default();
    let entity = world.spawn(Sprite::default());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut shapes = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            shapes = frame_shapes(inspector, world, &ctx, time, events, true).0;
        }
        (texts_in(&shapes), find_menus(&shapes))
    };
    let open = |texts: &[Text]| texts.iter().any(|(text, _)| text == "color");
    let (texts, menus) = run(&mut inspector, &mut world, Vec::new());
    assert!(open(&texts), "{texts:?}");
    let header = find(&texts, "Sprite", "Sprite");
    let (menu, dots) = menu_on(&menus, header);
    assert!(menu.max.x > 1550.0 && menu.max.x <= 1600.0, "{menu:?}");
    let off = dots.center() - menu.center();
    assert!(off.length() < 0.5, "{dots:?} off the middle of {menu:?}");
    let beside = egui::pos2(menu.min.x - 40.0, header.center().y);
    assert!(beside.x > header.max.x + 500.0, "{header:?}");
    let (texts, _) = run(&mut inspector, &mut world, click(Primary, beside));
    assert!(!open(&texts), "closed: {texts:?}");
    let (texts, _) = run(&mut inspector, &mut world, click(Primary, beside));
    assert!(open(&texts), "opened: {texts:?}");
    let (texts, _) = run(&mut inspector, &mut world, click(Primary, menu.center()));
    in_menu(&ctx, &texts, "Remove Component");
    assert!(open(&texts), "left open: {texts:?}");
}

/// In an Inspector panel narrower and shorter than its contents, a component's menu still shows.
///
/// Rows run past the right edge, cut off, and the scroll bar floats along that edge. The menu
/// shows at the end of the visible header, short of the bar. It opens from a click anywhere on its
/// button.
#[test]
fn a_components_menu_opens_in_a_panel_smaller_than_its_contents() {
    let mut world = World::default();
    let entity = world.spawn((Transform::IDENTITY, Sprite::default()));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
    let panel = egui::Rect::from_min_max(egui::pos2(1380.0, 0.0), egui::pos2(1600.0, 150.0));
    let mut time = 0.0;
    // The panel is drawn like the dock draws it: cut off at its edges, in the Inspector's scroll
    // area.
    let mut run = |events: Vec<egui::Event>| {
        let mut shapes = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let mut pass = Pass::default();
                let inspect = egui::UiBuilder::new().id_salt("Inspector").max_rect(panel);
                ui.scope_builder(inspect, |ui| {
                    ui.set_clip_rect(panel);
                    let scroll = egui::ScrollArea::vertical();
                    let pending = pending(&inspector, &world);
                    scroll.show(ui, |ui| {
                        inspector.inspect(&world, ui, &mut pass, &pending, Play::Stopped)
                    });
                });
                send(&mut inspector, &world, pass);
            });
            output.textures_delta.clear();
            shapes = output.shapes;
        }
        (texts_in(&shapes), find_menus(&shapes))
    };
    let (texts, menus) = run(Vec::new());
    // Axis rows run past the edge, so translation's Z button is cut off, undrawn.
    let row = |name: &str| texts.iter().position(|(text, _)| text == name);
    let (translation, rotation) = (row("translation").unwrap(), row("rotation").unwrap());
    let z = texts[translation..rotation]
        .iter()
        .any(|(text, _)| text == "Z");
    assert!(!z, "the axes within the panel: {texts:?}");
    let header = find(&texts, "Transform", "Transform");
    let (menu, _) = menu_on(&menus, header);
    assert!(panel.contains_rect(menu), "{menu:?} out of {panel:?}");
    assert!(
        menu.max.x > panel.max.x - 40.0,
        "{menu:?} at the panel's end"
    );
    let opened = |texts: &[Text]| texts.iter().any(|(text, _)| text == "Remove Component");
    let (texts, _) = run(click(Primary, menu.center()));
    in_menu(&ctx, &texts, "Remove Component");
    let (texts, _) = run(click(Primary, menu.center()));
    assert!(!opened(&texts), "closed: {texts:?}");
    let end = egui::pos2(menu.max.x - 1.0, menu.center().y);
    let (texts, _) = run(click(Primary, end));
    in_menu(&ctx, &texts, "Remove Component");
}

/// An enum with fields switches variant from a choice.
///
/// - To a variant it had while the entity was drawn: with the fields it had then.
/// - To a new variant: with defaults.
/// - On another entity: with defaults again.
#[test]
fn variants_switch_to_the_fields_they_had_or_their_defaults() {
    let mut world = World::default();
    let camera = |height| Camera {
        projection: Projection::Orthographic {
            height,
            near: -2.0,
            far: 2.0,
        },
        primary: false,
    };
    let [first, second] = [4.0, 6.0].map(|height| world.spawn(camera(height)));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, first));
    let clock = Cell::new(0.0);
    let run = |inspector: &mut Inspector, world: &mut World, events, tick| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            clock.set(clock.get() + 1.0);
            texts = frame_ticking(inspector, world, &ctx, clock.get(), events, tick).0;
        }
        texts
    };
    let switch = |inspector: &mut Inspector, world: &mut World, from: &str, to: &str| {
        let texts = run(inspector, world, Vec::new(), true);
        let choice = click(Primary, find(&texts, "projection", from).center());
        let texts = run(inspector, world, choice, true);
        run(
            inspector,
            world,
            click(Primary, in_menu(&ctx, &texts, to)),
            true,
        );
    };
    let projection =
        |world: &World, entity| world.get::<Camera>(entity).expect("a camera").projection;
    let orthographic = camera(4.0).projection;
    let perspective = |fov| Projection::Perspective { fov, near: 0.01 };
    let defaults = perspective(std::f32::consts::FRAC_PI_4);
    switch(&mut inspector, &mut world, "Orthographic", "Perspective");
    assert_eq!(projection(&world, first), defaults);
    switch(&mut inspector, &mut world, "Perspective", "Orthographic");
    assert_eq!(projection(&world, first), orthographic);
    switch(&mut inspector, &mut world, "Orthographic", "Perspective");
    assert_eq!(projection(&world, first), defaults);
    let texts = run(&mut inspector, &mut world, Vec::new(), true);
    let fov = beside(&texts, find(&texts, "projection", "fov"));
    run(&mut inspector, &mut world, click(Primary, fov), true);
    let typed = vec![egui::Event::Text("60".to_owned())];
    run(&mut inspector, &mut world, typed, true);
    run(&mut inspector, &mut world, enter(), true);
    let sixty = perspective((60.0 / (180.0 / PI)) as f32);
    assert_eq!(projection(&world, first), sixty);
    switch(&mut inspector, &mut world, "Perspective", "Orthographic");
    assert_eq!(projection(&world, first), orthographic);
    switch(&mut inspector, &mut world, "Orthographic", "Perspective");
    assert_eq!(projection(&world, first), sixty);
    inspector.pick(id(&world, second));
    switch(&mut inspector, &mut world, "Orthographic", "Perspective");
    assert_eq!(projection(&world, second), defaults);
}

/// An environment's sky switches between its clear color and Earth's atmosphere in its choice.
///
/// An image sky shows disabled in the choice, and says why on hover: its texture has no default.
#[test]
fn an_environments_sky_switches_to_the_atmosphere() {
    let mut world = World::default();
    let entity = world.spawn(crate::Environment::default());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let sky = |world: &World| world.get::<crate::Environment>(entity).expect("one").sky;
    let texts = run(&mut inspector, &mut world, Vec::new());
    let choice = click(Primary, find(&texts, "sky", "ClearColor").center());
    let texts = run(&mut inspector, &mut world, choice);
    let image = in_menu(&ctx, &texts, "Image");
    let texts = run(
        &mut inspector,
        &mut world,
        vec![egui::Event::PointerMoved(image)],
    );
    let why = (texts.iter()).any(|(text, _)| text.contains("a texture has no default"));
    assert!(why, "{texts:?}");
    let atmosphere = in_menu(&ctx, &texts, "Atmosphere");
    run(&mut inspector, &mut world, click(Primary, atmosphere));
    let earth = crate::Sky::Atmosphere(crate::Atmosphere::default());
    assert_eq!(sky(&world), earth);
    let texts = run(&mut inspector, &mut world, Vec::new());
    let choice = click(Primary, find(&texts, "sky", "Atmosphere").center());
    let texts = run(&mut inspector, &mut world, choice);
    let clear = in_menu(&ctx, &texts, "ClearColor");
    run(&mut inspector, &mut world, click(Primary, clear));
    assert_eq!(sky(&world), crate::Sky::ClearColor);
}

/// An option's checkbox turns it on and off, each time as an edit that undo reverses.
///
/// - An environment's reflections turn on with defaults.
/// - After tuning and an off-on cycle, they turn on with what they last held.
/// - On another entity, they turn on with defaults.
/// - A sprite's texture has no default, so its checkbox shows disabled, says why on hover, and
///   stays off.
#[test]
fn options_turn_on_with_what_they_last_held_or_their_defaults() {
    let mut world = World::default();
    let [first, second] = [0, 1].map(|_| world.spawn(crate::Environment::default()));
    let sprite = world.spawn(Sprite::default());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, first));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let reflections = |world: &World, entity| {
        let environment = world.get::<crate::Environment>(entity).expect("one");
        environment.reflections
    };
    let defaults = Some(crate::Reflections::default());
    let turn = |texts: &[Text], label| click(Primary, find(texts, "reflections", label).center());
    let texts = run(&mut inspector, &mut world, Vec::new());
    let texts = run(&mut inspector, &mut world, turn(&texts, "None"));
    assert_eq!(reflections(&world, first), defaults);
    let distance = beside(&texts, find(&texts, "reflections", "distance"));
    run(&mut inspector, &mut world, click(Primary, distance));
    let typed = vec![egui::Event::Text("30".to_owned())];
    run(&mut inspector, &mut world, typed);
    let texts = run(&mut inspector, &mut world, enter());
    let tuned = Some(crate::Reflections {
        distance: 30.0,
        ..crate::Reflections::default()
    });
    assert_eq!(reflections(&world, first), tuned);
    let texts = run(&mut inspector, &mut world, turn(&texts, "Some"));
    assert_eq!(reflections(&world, first), None);
    run(&mut inspector, &mut world, turn(&texts, "None"));
    assert_eq!(reflections(&world, first), tuned);
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(reflections(&world, first), None);
    inspector.pick(id(&world, second));
    let texts = run(&mut inspector, &mut world, Vec::new());
    run(&mut inspector, &mut world, turn(&texts, "None"));
    assert_eq!(reflections(&world, second), defaults);
    inspector.pick(id(&world, sprite));
    let texts = run(&mut inspector, &mut world, Vec::new());
    let none = find(&texts, "texture", "None").center();
    let texts = run(
        &mut inspector,
        &mut world,
        vec![egui::Event::PointerMoved(none)],
    );
    let why = (texts.iter()).any(|(text, _)| text.contains("a texture has no default"));
    assert!(why, "{texts:?}");
    let edits = logged(&world);
    run(&mut inspector, &mut world, click(Primary, none));
    assert_eq!(world.get::<Sprite>(sprite).expect("a sprite").texture, None);
    assert_eq!(logged(&world), edits);
}

/// An option that's on and holds a struct keeps its fields within its row.
///
/// With every option on, each of an environment's rows ends above the next row's start.
/// Regression: a grid centered the content in the previous frame's row height, which put its last
/// field on the next row.
#[test]
fn options_holding_structs_keep_within_their_rows() {
    let mut world = World::default();
    let entity = world.spawn(crate::Environment {
        auto_exposure: Some(crate::AutoExposure::default()),
        bounce_light: Some(crate::BounceLight::default()),
        fog: Some(crate::Fog::default()),
        reflections: Some(crate::Reflections::default()),
        depth_of_field: Some(crate::DepthOfField::default()),
        motion_blur: Some(crate::MotionBlur::default()),
        ..crate::Environment::default()
    });
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut texts = Vec::new();
    for time in 1..=3 {
        texts = frame(&mut inspector, &mut world, &ctx, time.into(), Vec::new()).0;
    }
    let rows = [
        "exposure",
        "auto_exposure",
        "tonemapper",
        "ambient_occlusion",
        "bounce_light",
        "fog",
        "reflections",
        "depth_of_field",
        "motion_blur",
        "lens",
    ];
    let mut starts = Vec::new();
    for row in rows {
        let after = starts.last().copied().unwrap_or(0);
        let found = texts[after..].iter().position(|(text, _)| text == row);
        starts.push(after + found.unwrap_or_else(|| panic!("no {row}: {texts:?}")));
    }
    for (i, pair) in starts.windows(2).enumerate() {
        let next = rows.get(i + 2).map_or(texts.len(), |_| starts[i + 2]);
        let bottom = texts[pair[0]..pair[1]].iter().map(|(_, rect)| rect.max.y);
        let top = texts[pair[1]..next].iter().map(|(_, rect)| rect.min.y);
        let (bottom, top) = (
            bottom.fold(f32::MIN, f32::max),
            top.fold(f32::MAX, f32::min),
        );
        assert!(
            bottom <= top,
            "{}'s row ends at {bottom}, below {}'s start at {top}",
            rows[i],
            rows[i + 1]
        );
    }
}

/// A variant holding opaque state shows disabled in its enum's choice, and can't be switched to.
///
/// No value makes opaque state. The variant says why on hover.
#[test]
fn a_variant_that_holds_whats_opaque_shows_disabled() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let texts = run(&mut inspector, &mut world, Vec::new());
    let choice = click(Primary, find(&texts, "form", "Point").center());
    let texts = run(&mut inspector, &mut world, choice);
    let held = in_menu(&ctx, &texts, "Held");
    let hovered = vec![egui::Event::PointerMoved(held)];
    let texts = run(&mut inspector, &mut world, hovered);
    let why = "at `0`: it's opaque: reflection keeps one, but doesn't make one";
    assert!(texts.iter().any(|(text, _)| text == why), "{texts:?}");
    run(&mut inspector, &mut world, click(Primary, held));
    let form = &world.get::<Everything>(entity).expect("everything").form;
    assert_eq!(form, &Form::Point);
    assert_eq!(logged(&world), 0);
}

/// An axis button resets only its component to the default. Each click is an edit.
///
/// - a translation's x to 0 (its type's default);
/// - a scale's y to 1 (the transform's);
/// - the x of a sprite rect's bottom right to 1 (the sprite's);
/// - a rotation's angle about z to the default rotation's, keeping the others.
#[test]
fn axis_buttons_set_their_component_to_its_default() {
    let mut world = World::default();
    let transform = Transform {
        translation: DVec3::new(1.0, 2.0, 3.0),
        rotation: Quat::from_euler(EulerRot::ZYX, 0.3, 0.2, 0.1),
        scale: Vec3::new(2.0, 3.0, 4.0),
    };
    let sprite = Sprite {
        rect: [Vec2::new(0.1, 0.2), Vec2::new(0.5, 0.6)],
        ..Sprite::default()
    };
    let entity = world.spawn((transform, sprite));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let buttons: [&[&str]; 4] = [
        &["translation", "X"],
        &["scale", "Y"],
        &["rect", "[1]", "X"],
        &["rotation", "Z"],
    ];
    for button in buttons {
        let texts = run(&mut inspector, &mut world, Vec::new());
        let at = find_after(&texts, button).center();
        run(&mut inspector, &mut world, click(Primary, at));
    }
    let set = world.get::<Transform>(entity).expect("a transform");
    assert_eq!(set.translation, DVec3::new(0.0, 2.0, 3.0));
    assert_eq!(set.scale, Vec3::new(2.0, 1.0, 4.0));
    let (z, y, x) = set.rotation.to_euler(EulerRot::ZYX);
    let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
    assert!(
        near(z, 0.0) && near(y, 0.2) && near(x, 0.1),
        "{x}, {y}, {z}"
    );
    let rect = world.get::<Sprite>(entity).expect("a sprite").rect;
    assert_eq!(rect, [Vec2::new(0.1, 0.2), Vec2::new(1.0, 0.6)]);
    assert_eq!(logged(&world), 4);
}

/// Axis button labels never draw in an unbound family.
///
/// They draw in [`crate::BOLD`]'s family where the context binds it, as the engine's context does.
/// Otherwise they draw in egui's proportional family (egui's own fonts, or a game's).
#[test]
fn axis_buttons_are_bold_where_the_family_is_bound() {
    fn families(shapes: &[egui::epaint::ClippedShape]) -> Vec<(String, egui::FontFamily)> {
        let mut found = Vec::new();
        for shape in crate::testing::painted(shapes) {
            if let egui::Shape::Text(text) = shape {
                for section in &text.galley.job.sections {
                    let bytes = &section.byte_range;
                    let part = &text.galley.text()[bytes.start.0..bytes.end.0];
                    found.push((part.to_owned(), section.format.font_id.family.clone()));
                }
            }
        }
        found
    }
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let bold = egui::FontFamily::Name(crate::BOLD.into());
    for (ctx, family) in [
        (crate::egui_context(), bold),
        (egui::Context::default(), egui::FontFamily::Proportional),
    ] {
        let mut inspector = Inspector::default();
        inspector.pick(id(&world, entity));
        let mut found = Vec::new();
        for time in 0..3 {
            let time = f64::from(time);
            let (shapes, _) =
                frame_shapes(&mut inspector, &mut world, &ctx, time, Vec::new(), true);
            found = families(&shapes);
        }
        for axis in ["X", "Y", "Z"] {
            let drawn = found.iter().filter(|(text, _)| text == axis);
            let drawn_in: Vec<&egui::FontFamily> = drawn.map(|(_, family)| family).collect();
            assert_eq!(drawn_in, [&family; 3], "{axis}");
        }
    }
}

/// An axis drag sets only that component, at its own path.
///
/// So a system that moves another component between frames keeps its move. The drag is one edit,
/// and undo takes back only that component.
#[test]
fn an_axis_drag_sets_its_component_alone() {
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events, tick| {
        time += 1.0;
        frame_ticking(inspector, world, &ctx, time, events, tick)
    };
    let mut texts = Vec::new();
    for _ in 0..3 {
        texts = run(&mut inspector, &mut world, Vec::new(), true).0;
    }
    let at = beside(&texts, find_after(&texts, &["translation", "X"]));
    let translation = |world: &World| {
        world
            .get::<Transform>(entity)
            .expect("a transform")
            .translation
    };
    let mut sets = 0;
    for events in slide(at) {
        sets += run(&mut inspector, &mut world, events, false).1;
        let moved = world.get_mut::<Transform>(entity).expect("a transform");
        moved.translation.y += 1.0;
        apply(&mut inspector, &mut world);
    }
    let dragged = translation(&world);
    assert!(sets > 1 && dragged.x != 0.0, "{sets} sets, to {dragged}");
    assert_eq!(dragged.y, 5.0);
    assert_eq!(logged(&world), 1, "one edit");
    run(
        &mut inspector,
        &mut world,
        shortcut(egui::Key::Z, false),
        true,
    );
    assert_eq!(translation(&world), DVec3::new(0.0, 5.0, 0.0));
}

/// Sets of a vector and its components that wait for a tick draw the vector as they'll make it.
///
/// They apply in order. The tick then makes the vector so.
#[test]
fn sets_of_a_vector_and_of_its_components_draw_in_order() {
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let set = |path: &str, value| Edit {
        component: "Transform".to_owned(),
        path: path.to_owned(),
        value,
    };
    let whole = |x, y, z| Value::DVec3(DVec3::new(x, y, z));
    let mut time = 0.0;
    for (sets, made) in [
        (
            vec![
                set("translation", whole(1.5, 2.5, 3.5)),
                set("translation.x", Value::F64(7.5)),
            ],
            Vec3::new(7.5, 2.5, 3.5),
        ),
        (
            vec![
                set("translation.y", Value::F64(8.5)),
                set("translation", whole(4.5, 5.5, 6.5)),
            ],
            Vec3::new(4.5, 5.5, 6.5),
        ),
    ] {
        send(
            &mut inspector,
            &world,
            Pass {
                sets,
                ..Pass::default()
            },
        );
        let mut texts = Vec::new();
        for _ in 0..3 {
            time += 1.0;
            let drawn = frame_ticking(&mut inspector, &mut world, &ctx, time, Vec::new(), false);
            texts = drawn.0;
        }
        let shown = ["X", "Y", "Z"].map(|axis| {
            let (text, _) = next_to(&texts, find_after(&texts, &["translation", axis]));
            text.trim_start_matches('\u{2007}')
                .parse::<f32>()
                .unwrap_or_else(|_| panic!("a number: {text}"))
        });
        assert_eq!(Vec3::from(shown), made, "{texts:?}");
        apply(&mut inspector, &mut world);
        let held = world.get::<Transform>(entity).expect("a transform");
        assert_eq!(held.translation, made.as_dvec3());
    }
}

/// A vector's numbers keep their places as they change.
///
/// Each axis field takes an equal share of the row. Its centered number keeps its width as digits
/// change and the sign comes and goes (a minus sign or a figure space). A number showing as zero
/// shows no minus.
#[test]
fn a_vectors_numbers_hold_still_as_they_change() {
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut numbers = Vec::new();
    let mut ys = Vec::new();
    for (x, shown) in [
        (0.0, "\u{2007}0.00"),
        (-1.5, "\u{2212}1.50"),
        // Same last digit as the first two, so where their ink ends compares widths.
        (9.5, "\u{2007}9.50"),
        (-12345.5, "\u{2212}12345.50"),
        (-1e-9, "\u{2007}0.00"),
    ] {
        let transform = world.get_mut::<Transform>(entity).expect("a transform");
        transform.translation.x = x;
        let mut texts = Vec::new();
        for _ in 0..3 {
            time += 1.0;
            texts = frame(&mut inspector, &mut world, &ctx, time, Vec::new()).0;
        }
        let (number, at) = next_to(&texts, find_after(&texts, &["translation", "X"]));
        assert_eq!(number, shown, "{x}");
        // Where ink ends, because a start would include a figure space's blank.
        numbers.push(at.max.x);
        ys.push(find_after(&texts, &["translation", "Y"]).min.x);
    }
    assert!(
        numbers[..3].iter().all(|&end| end == numbers[0]),
        "{numbers:?}"
    );
    assert!(ys.iter().all(|&y| y == ys[0]), "{ys:?}");
}

/// In a panel as narrow as the editor's first Inspector, a vector's axes share what shows of their
/// row.
///
/// The panel is cut off in its scroll area, like the dock draws it. The last axis ends within the
/// panel, short of the scroll bar. It stays put at any value the first axis shows.
#[test]
fn a_vectors_axes_fit_a_panel_as_narrow_as_the_editors() {
    let mut world = World::default();
    let turned = Transform {
        translation: DVec3::new(-1.875, 0.0, -1.25),
        ..Transform::IDENTITY
    };
    let entity = world.spawn(turned);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 900.0));
    let panel = egui::Rect::from_min_max(egui::pos2(1280.0, 0.0), egui::pos2(1600.0, 900.0));
    let scroll = &ctx.global_style().spacing.scroll;
    let edge = panel.max.x - scroll.bar_width - scroll.bar_outer_margin;
    let mut time = 0.0;
    let mut zs = Vec::new();
    for x in [-1.875, 0.0] {
        let transform = world.get_mut::<Transform>(entity).expect("a transform");
        transform.translation.x = x;
        let mut texts = Vec::new();
        for _ in 0..4 {
            time += 1.0;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let mut pass = Pass::default();
                let inspect = egui::UiBuilder::new().id_salt("Inspector").max_rect(panel);
                ui.scope_builder(inspect, |ui| {
                    ui.set_clip_rect(panel);
                    let scroll = egui::ScrollArea::vertical();
                    let pending = pending(&inspector, &world);
                    scroll.show(ui, |ui| {
                        inspector.inspect(&world, ui, &mut pass, &pending, Play::Stopped)
                    });
                });
                send(&mut inspector, &world, pass);
            });
            output.textures_delta.clear();
            texts = texts_in(&output.shapes);
        }
        let z = find_after(&texts, &["translation", "Z"]);
        let (number, at) = next_to(&texts, z);
        assert_eq!(number, "\u{2212}1.25");
        assert!(at.max.x < edge, "{at:?} past {edge}: {texts:?}");
        zs.push(z);
    }
    assert_eq!(zs[0], zs[1]);
}

/// A value refused for a vector's component shows under the vector's row.
#[test]
fn a_value_refused_for_a_component_shows_under_its_vector() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let refused = Edit {
        component: "Everything".to_owned(),
        path: "offset.x".to_owned(),
        value: Value::UInt(1),
    };
    inspector.set_now(&mut world, inspector.picked, refused);
    let says = format!(
        "can't set `Everything.offset.x` of entity {}: expected F32, got UInt",
        id(&world, entity)
    );
    let mut texts = Vec::new();
    for time in 0..3 {
        let drawn = frame(
            &mut inspector,
            &mut world,
            &ctx,
            f64::from(time),
            Vec::new(),
        );
        texts = drawn.0;
    }
    let offset = find(&texts, "Everything", "offset");
    let message = find(&texts, "offset", &says);
    assert!(message.min.y > offset.max.y, "{texts:?}");
}

/// A link gesture is one edit, at any input the panels see meanwhile.
///
/// A drag in the game's view doesn't pass through the panels' input. Across passes whose cues let
/// go, press and release, the gesture's sets are amends of one gesture. The gesture's seal ends it,
/// and one undo reverses it. Its first set ends an ongoing panel edit, and a panel set ends the
/// gesture.
#[test]
fn a_gesture_of_the_links_is_one_edit_whatever_the_panels_cues() {
    let mut world = World::default();
    let entity = world.spawn((Transform::IDENTITY, everything()));
    let picked = id(&world, entity);
    let mut inspector = Inspector::default();
    inspector.pick(picked);
    let link = inspector.link();
    let at = |x: f64| Value::DVec3(DVec3::new(x, 0.0, 0.0));
    let count = |n| Edit {
        component: "Everything".to_owned(),
        path: "count".to_owned(),
        value: Value::UInt(n),
    };
    let held = || Cues {
        held: true,
        ..Cues::default()
    };
    send(
        &mut inspector,
        &world,
        Pass {
            sets: vec![count(7)],
            cues: held(),
            ..Pass::default()
        },
    );
    let cues = [
        Cues::default(),
        Cues {
            pressed: true,
            held: true,
            ..Cues::default()
        },
        Cues {
            released: true,
            ..Cues::default()
        },
    ];
    for (x, cues) in [1.0, 2.0, 3.0].into_iter().zip(cues) {
        link.set(picked, "Transform", "translation", at(x));
        send(
            &mut inspector,
            &world,
            Pass {
                cues,
                ..Pass::default()
            },
        );
    }
    link.seal();
    send(&mut inspector, &world, Pass::default());
    assert_eq!(sent_names(), ["Set 0", "Set 1", "Set 1", "Set 1"]);
    assert!(
        inspector.gesture.is_none(),
        "the link's seal ended its gesture"
    );
    apply(&mut inspector, &mut world);
    let translation = |world: &World| world.get::<Transform>(entity).map(|at| at.translation);
    assert_eq!(translation(&world), Some(DVec3::new(3.0, 0.0, 0.0)));
    assert_eq!(logged(&world), 2, "the count's, and the link's");
    make(
        &mut inspector,
        &mut world,
        Pass {
            chosen: Some(Step::Undo),
            ..Pass::default()
        },
    );
    assert_eq!(translation(&world), Some(DVec3::ZERO));
    let typed = world.get::<Everything>(entity).map(|all| all.count);
    assert_eq!(typed, Some(7));
    link.set(picked, "Transform", "translation", at(4.0));
    send(&mut inspector, &world, Pass::default());
    send(
        &mut inspector,
        &world,
        Pass {
            sets: vec![count(9)],
            cues: held(),
            ..Pass::default()
        },
    );
    assert_eq!(sent_names(), ["Set 0", "Set 1"]);
}

/// A link set belongs to its entity, at any pick when it's queued.
///
/// Here the pick is an entity picked through the link in the same pass.
#[test]
fn a_set_through_the_link_is_its_entitys_whatever_is_picked() {
    let mut world = World::default();
    let [a, b] = [(); 2].map(|()| world.spawn(everything()));
    let [a_id, b_id] = [a, b].map(|entity| id(&world, entity));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let link = inspector.link();
    link.set(a_id, "Everything", "count", Value::UInt(7));
    link.pick(Some(b_id));
    frame(&mut inspector, &mut world, &ctx, 1.0, Vec::new());
    let count = |entity| world.get::<Everything>(entity).map(|all| all.count);
    assert_eq!([count(a), count(b)], [Some(7), Some(42)]);
    assert_eq!((inspector.picked, link.picked()), (Some(b_id), Some(b_id)));
}

/// Link sets wait from their frame until a tick makes them.
///
/// A drag's sets and the undo after them in one queue leave the world as it was, with nothing
/// waiting. A refused set is dropped.
#[test]
fn the_links_sets_wait_until_a_tick_makes_them() {
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let picked = id(&world, entity);
    let mut inspector = Inspector::default();
    let link = inspector.link();
    let at = |x: f64| Value::DVec3(DVec3::new(x, 0.0, 0.0));
    assert!(!link.waiting());
    link.set(picked, "Transform", "translation", at(1.0));
    assert!(link.waiting(), "from the set");
    send(&mut inspector, &world, Pass::default());
    link.set(picked, "Transform", "translation", at(2.0));
    send(
        &mut inspector,
        &world,
        Pass {
            chosen: Some(Step::Undo),
            ..Pass::default()
        },
    );
    assert!(link.waiting(), "until a tick");
    apply(&mut inspector, &mut world);
    assert!(!link.waiting());
    assert_eq!(world.get::<Transform>(entity), Some(&Transform::IDENTITY));
    // A non-unit rotation, which the world refuses.
    let skewed = Value::Quat(Quat::from_xyzw(0.0, 0.0, 2.0, 1.0));
    link.set(picked, "Transform", "rotation", skewed);
    make(&mut inspector, &mut world, Pass::default());
    assert!(!link.waiting());
    assert_eq!(world.get::<Transform>(entity), Some(&Transform::IDENTITY));
}

/// The panel draws a field as the link's waiting set will make it, from the set's frame.
///
/// The set applies after earlier queued sets.
#[test]
fn the_panel_draws_the_links_sets_from_the_frame_theyre_made() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let picked = id(&world, entity);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(picked);
    let link = inspector.link();
    for time in 0..3 {
        frame(
            &mut inspector,
            &mut world,
            &ctx,
            f64::from(time),
            Vec::new(),
        );
    }
    let count = |n| Edit {
        component: "Everything".to_owned(),
        path: "count".to_owned(),
        value: Value::UInt(n),
    };
    send(
        &mut inspector,
        &world,
        Pass {
            sets: vec![count(9)],
            ..Pass::default()
        },
    );
    link.set(picked, "Everything", "count", Value::UInt(7));
    for time in 3..5 {
        let time = f64::from(time);
        let (texts, _) = frame_ticking(&mut inspector, &mut world, &ctx, time, Vec::new(), false);
        let (shown, _) = next_to(&texts, find(&texts, "Everything", "count"));
        assert_eq!(shown, "7", "{time}");
    }
    let held = world.get::<Everything>(entity).map(|all| all.count);
    assert_eq!(held, Some(42), "until a tick");
}

/// The link picks a living entity as the next pass starts, and opens the rows above it.
///
/// It unpicks for a despawned entity's ID, an ID no entity had, or none. With no pick asked for,
/// the pick stays.
#[test]
fn the_link_picks_a_living_entity_and_unpicks_for_any_other() {
    let mut world = World::default();
    let [parent, child, gone] = ["parent", "child", "gone"].map(|name| world.spawn(called(name)));
    world.set_parent(child, Some(parent)).expect("no cycle");
    let [parent_id, child_id, gone_id] = [parent, child, gone].map(|entity| id(&world, entity));
    world.despawn(gone).expect("alive");
    let unknown: EntityId = "0123456789abcdef".parse().expect("an ID");
    assert_eq!(world.entity(unknown), None);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let link = inspector.link();
    let mut time = 0.0;
    let mut pass = |inspector: &mut Inspector, world: &mut World| {
        time += 1.0;
        frame(inspector, world, &ctx, time, Vec::new());
    };
    link.pick(Some(child_id));
    pass(&mut inspector, &mut world);
    assert_eq!(
        (inspector.picked, link.picked()),
        (Some(child_id), Some(child_id))
    );
    assert!(inspector.expanded.contains(&parent_id));
    for asked in [Some(gone_id), Some(unknown), None] {
        inspector.pick(child_id);
        link.pick(asked);
        pass(&mut inspector, &mut world);
        assert_eq!((inspector.picked, link.picked()), (None, None), "{asked:?}");
    }
    inspector.pick(child_id);
    pass(&mut inspector, &mut world);
    assert_eq!(link.picked(), Some(child_id));
}

/// A restored world is another world, so it drops the link's sets no pass has taken.
///
/// It also drops the pick the link asked for. The sets a pass took applied to the world they were
/// made in.
#[test]
fn another_world_drops_what_the_link_asked_of_the_one_before() {
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let picked = id(&world, entity);
    let snapshot = world.clone();
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let link = inspector.link();
    update(&mut inspector, &world);
    let at = |x: f64| Value::DVec3(DVec3::new(x, 0.0, 0.0));
    link.set(picked, "Transform", "translation", at(1.0));
    make(&mut inspector, &mut world, Pass::default());
    let moved = world.get::<Transform>(entity).map(|at| at.translation);
    assert_eq!(moved, Some(DVec3::new(1.0, 0.0, 0.0)));
    link.set(picked, "Transform", "translation", at(2.0));
    link.pick(Some(picked));
    world.clone_from(&snapshot);
    update(&mut inspector, &world);
    assert!(!link.waiting() && link.pending().is_empty());
    assert_eq!(world.get::<Transform>(entity), Some(&Transform::IDENTITY));
    frame(&mut inspector, &mut world, &ctx, 1.0, Vec::new());
    assert_eq!((inspector.picked, link.picked()), (None, None));
}

/// The link counts the undos and redos the passes ask for, from the Edit menu or the keys.
#[test]
fn the_link_counts_the_undos_and_redos_asked_for() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, entity));
    let link = inspector.link();
    assert_eq!(link.stepped(), 0);
    send(
        &mut inspector,
        &world,
        Pass {
            chosen: Some(Step::Undo),
            ..Pass::default()
        },
    );
    assert_eq!(link.stepped(), 1);
    send(
        &mut inspector,
        &world,
        Pass {
            cues: Cues {
                step: Some(Step::Redo),
                ..Cues::default()
            },
            ..Pass::default()
        },
    );
    assert_eq!(link.stepped(), 2);
    send(&mut inspector, &world, Pass::default());
    assert_eq!(link.stepped(), 2, "a pass without a step");
    frame(
        &mut inspector,
        &mut world,
        &ctx,
        1.0,
        shortcut(egui::Key::Z, false),
    );
    assert_eq!(link.stepped(), 3);
}

/// Between passes the link keeps only the latest value of each field of its gesture.
///
/// A seal keeps earlier values apart. A second seal ends nothing more.
#[test]
fn the_link_keeps_the_latest_value_of_each_field_between_passes() {
    let link = Inspector::default().link();
    let [a, b]: [EntityId; 2] =
        ["0123456789abcdef", "fedcba9876543210"].map(|id| id.parse().expect("an ID"));
    let at = |x: f64| Value::DVec3(DVec3::new(x, 0.0, 0.0));
    for x in [1.0, 2.0] {
        link.set(a, "Transform", "translation", at(x));
        link.set(b, "Transform", "translation", at(x));
    }
    link.set(
        a,
        "Transform",
        "scale",
        Value::Vec3(Vec3::new(5.0, 0.0, 0.0)),
    );
    link.seal();
    link.seal();
    link.set(a, "Transform", "translation", at(3.0));
    let set = |id, path: &str, value| Some((id, "Transform".to_owned(), path.to_owned(), value));
    assert_eq!(
        link.pending(),
        [
            set(a, "translation", at(2.0)),
            set(b, "translation", at(2.0)),
            set(a, "scale", Value::Vec3(Vec3::new(5.0, 0.0, 0.0))),
            None,
            set(a, "translation", at(3.0))
        ]
    );
}

/// A debug build refuses a link set of a whole component or a list element index.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a link sets a field of a component's own")]
fn a_link_refuses_a_set_inside_another_kind_of_field() {
    let link = Inspector::default().link();
    let id: EntityId = "0123456789abcdef".parse().expect("an ID");
    link.set(id, "Everything", "rect[0]", Value::Vec2(Vec2::ZERO));
}

/// A debug build refuses a link set of a struct whole, whose fields the panels set at their own
/// paths.
///
/// The refusal comes as the next pass takes the set. The panel couldn't draw the set beside the
/// panels' sets.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "got `inner` of `Everything`")]
fn a_link_refuses_a_set_of_a_struct_whole() {
    let mut world = World::default();
    let entity = world.spawn(everything());
    let mut inspector = Inspector::default();
    let link = inspector.link();
    let picked = id(&world, entity);
    link.set(picked, "Everything", "inner", Value::Bool(false));
    inspector.follow(&world);
}

/// A field's latest link set goes after the sets made since the field's last link set.
///
/// So a vector set whole and then one component still apply in that order.
#[test]
fn the_links_latest_set_of_a_field_comes_after_those_made_since() {
    let link = Inspector::default().link();
    let id: EntityId = "0123456789abcdef".parse().expect("an ID");
    let whole = |x: f64| Value::DVec3(DVec3::splat(x));
    link.set(id, "Transform", "translation", whole(1.0));
    link.set(id, "Transform", "translation.x", Value::F64(5.0));
    link.set(id, "Transform", "translation", whole(2.0));
    let set = |path: &str, value| Some((id, "Transform".to_owned(), path.to_owned(), value));
    let expected = [
        set("translation.x", Value::F64(5.0)),
        set("translation", whole(2.0)),
    ];
    assert_eq!(link.pending(), expected);
}

/// A link create queues after earlier link sets, ends their gesture, and makes a root at the
/// next tick.
///
/// The Inspector picks the root, and one undo takes back only the create. A refused create (of a
/// type the world lacks) shows above the components, like the menu's.
#[test]
fn a_create_through_the_link_makes_a_root_and_picks_it() {
    let mut world = World::default();
    world.register::<Name>().expect("registered");
    let entity = world.spawn(Transform::IDENTITY);
    let picked = id(&world, entity);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let link = inspector.link();
    let at = Value::DVec3(DVec3::new(1.0, 0.0, 0.0));
    link.set(picked, "Transform", "translation", at);
    let made = Transform {
        translation: DVec3::new(0.0, 2.0, 0.0),
        ..Transform::IDENTITY
    };
    let components: Vec<(Ident, Value)> = vec![
        ("Name".into(), called("Rock").to_value()),
        ("Transform".into(), made.to_value()),
    ];
    link.create(components);
    assert!(!link.idle(), "until a pass takes it");
    assert_eq!(link.creates().len(), 1);
    send(&mut inspector, &world, Pass::default());
    assert_eq!(sent_names(), ["Set 0", "Create"]);
    assert!(link.creates().is_empty());
    apply(&mut inspector, &mut world);
    let mut named = world.query::<(Entity, &Name)>();
    let rock = named.find_map(|(entity, name)| (name.0 == "Rock").then_some(entity));
    let rock = rock.expect("made");
    assert_eq!(world.get::<Transform>(rock), Some(&made));
    assert_eq!(world.parent(rock).expect("alive"), None, "a root");
    assert_eq!(inspector.picked, Some(id(&world, rock)));
    make(
        &mut inspector,
        &mut world,
        Pass {
            chosen: Some(Step::Undo),
            ..Pass::default()
        },
    );
    assert_eq!(world.entity(id(&world, entity)), Some(entity));
    let translation = world.get::<Transform>(entity).map(|at| at.translation);
    assert_eq!(translation, Some(DVec3::X), "the set stays");
    assert_eq!(
        world.entities(None).expect("all").len(),
        1,
        "the create undone"
    );
    // Refused at the first frame's tick, shown from the next.
    link.create(vec![("Nothing".into(), Value::Bool(true))]);
    frame(&mut inspector, &mut world, &ctx, 1.0, Vec::new());
    let (texts, _) = frame(&mut inspector, &mut world, &ctx, 2.0, Vec::new());
    let said = inspector.not_done.clone().expect("refused");
    assert!(texts.iter().any(|(text, _)| *text == said), "{texts:?}");
}

/// A link set of a component the picked entity lacks is refused above its components.
///
/// No field is drawn for it, so the refusal shows like an operation's, not beside a field.
#[test]
fn a_links_set_of_a_component_the_entity_hasnt_shows_above_its_components() {
    let mut world = World::default();
    world.register::<Sprite>().expect("registered");
    let entity = world.spawn(Transform::IDENTITY);
    let picked = id(&world, entity);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(picked);
    let link = inspector.link();
    // Refused at the first frame's tick, shown from the next.
    link.set(picked, "Sprite", "color", Value::Vec4(Vec4::ONE));
    frame(&mut inspector, &mut world, &ctx, 1.0, Vec::new());
    let (texts, _) = frame(&mut inspector, &mut world, &ctx, 2.0, Vec::new());
    assert!(inspector.refusals.is_empty());
    let said = inspector.not_done.clone().expect("refused");
    assert!(said.contains("has no `Sprite`"), "{said}");
    let (_, under) = texts.iter().find(|(text, _)| *text == said).expect("shown");
    let (_, heading) = (texts.iter())
        .find(|(text, _)| *text == format!("Entity {picked}"))
        .expect("the heading");
    assert!(under.max.y <= heading.min.y, "above the components");
}

mod remote {
    use std::thread;
    use std::time::{Duration, Instant};

    use gg_api::Session;

    use super::*;
    use crate::api::Api;
    use crate::layer::Stack;
    use crate::main_loop::Stepper;

    /// How long a test waits for what should come in a few frames, before it fails instead of
    /// hanging.
    const DEADLINE: Duration = Duration::from_secs(20);

    /// A game whose API serves its world on this thread, like its frames would.
    struct Game {
        api: Api,
        cx: Context,
        stack: Stack,
        stepper: Stepper,
    }

    impl Game {
        fn frame(&mut self) {
            self.api
                .serve(&mut self.cx, &mut self.stack, &mut self.stepper);
            self.stepper.step(Tick::DT, |_| true, || Duration::ZERO);
        }
    }

    /// Draws a frame of a remote Inspector's panels, like [`panels`].
    ///
    /// The frame's `ui` takes in the game's answers first. Then it sends the pass and tells its
    /// link the pick and its place. `give` adds to the pass before it's sent. Returns the texts.
    fn frame(
        inspector: &mut Inspector,
        ctx: &egui::Context,
        time: f64,
        give: impl FnOnce(&mut Pass),
    ) -> Vec<String> {
        let mut remote = inspector.remote.take().expect("a remote Inspector");
        remote.update(inspector);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 4000.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            ..egui::RawInput::default()
        };
        let mut give = Some(give);
        let mut output = ctx.run_ui(input, |ui| {
            let mut pass = Pass::default();
            inspector.follow(&remote);
            let (left, right) = ui.max_rect().split_left_right_at_fraction(0.5);
            let entities = egui::UiBuilder::new().id_salt("Entities").max_rect(left);
            ui.scope_builder(entities, |ui| inspector.entities(&remote, ui, &mut pass));
            let pending = remote.pending(inspector.picked);
            let inspect = egui::UiBuilder::new().id_salt("Inspector").max_rect(right);
            ui.scope_builder(inspect, |ui| {
                inspector.inspect(&remote, ui, &mut pass, &pending, Play::Stopped);
            });
            if let Some(give) = give.take() {
                give(&mut pass);
            }
            remote.send(pass, inspector);
        });
        output.textures_delta.clear();
        let linked = &mut *inspector.link.borrow_mut();
        linked.picked = inspector.picked;
        linked.placed = remote.placed(inspector.picked);
        inspector.remote = Some(remote);
        texts_in(&output.shapes)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    /// Runs frames of `game` and `inspector` until `until` holds of the texts and the game.
    ///
    /// The first frame is given `give`. Returns the texts.
    fn until(
        inspector: &mut Inspector,
        game: &mut Game,
        ctx: &egui::Context,
        time: &mut f64,
        give: impl FnOnce(&mut Pass),
        until: impl Fn(&[String], &Game) -> bool,
    ) -> Vec<String> {
        let start = Instant::now();
        let mut give = Some(give);
        loop {
            assert!(start.elapsed() < DEADLINE, "it never came");
            game.frame();
            *time += 1.0 / 60.0;
            let texts = frame(inspector, ctx, *time, |pass| {
                if let Some(give) = give.take() {
                    give(pass);
                }
            });
            if until(&texts, game) {
                return texts;
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn x(game: &Game, entity: Entity) -> f32 {
        let transform = game.cx.world().get::<Transform>(entity);
        transform.expect("a transform").translation.x as f32
    }

    /// A remote Inspector, through a game's API:
    ///
    /// - lists the game's entities as they come and go;
    /// - shows the pick, its components in registration order;
    /// - sets a field in a gesture one undo reverses, its Edit menu naming the edit;
    /// - creates and picks an entity, as for one its link creates.
    ///
    /// A link set of a component the entity lacks is refused above its components.
    #[test]
    fn a_remote_inspector_shows_and_edits_a_game_through_the_api() {
        let app = "Remote Inspector";
        let events: &'static gg_core::log::Events = Box::leak(Box::default());
        let api = Api::start(app, (false, None), None, events, None, None, None);
        let api = api.expect("the API starts");
        let file = Session::file_name(app, std::process::id());
        let path = crate::beside_exe("sessions").join(file);
        let text = std::fs::read(path).expect("the session file");
        let session: Session = serde_json::from_slice(&text).expect("a session");
        let mut cx = Context::seeded(6);
        let world = cx.world_mut();
        let hero = world.spawn((Transform::IDENTITY, called("Hero")));
        let kid = world.spawn((Transform::IDENTITY, called("Kid")));
        world.set_parent(kid, Some(hero)).expect("no cycle");
        let (hero_id, kid_id) = (id(world, hero), id(world, kid));
        let mut stepper = Stepper::default();
        stepper.pause();
        let mut game = Game {
            api,
            cx,
            stack: Stack::default(),
            stepper,
        };
        let mut inspector = Inspector::remote("editor");
        inspector.link().reach(Some(session));
        let (ctx, mut time) = (crate::egui_context(), 0.0);
        let has = |texts: &[String], text: &str| texts.iter().any(|shown| shown == text);
        let texts = until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |_| {},
            |texts, _| has(texts, "Hero") && has(texts, "2 entities"),
        );
        assert!(!has(&texts, "Kid"), "{texts:?}");
        inspector.link().pick(Some(hero_id));
        let heading = format!("Hero, entity {hero_id}");
        let texts = until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |_| {},
            |texts, _| has(texts, &heading) && has(texts, "Transform"),
        );
        assert!(has(&texts, &format!("Children: {kid_id}")), "{texts:?}");
        // Placed in world space by the read that shows it, the Inspector's first reach.
        let placed = inspector.link().placed().expect("placed");
        let expected = Placement {
            id: hero_id,
            local: Transform::IDENTITY,
            space: crate::ecs::GlobalTransform::IDENTITY,
            bounds: None,
            node: false,
            generation: 1,
        };
        assert_eq!(placed, expected);
        let own = game.cx.world().components_of(hero).expect("alive");
        let own: Vec<&str> = own.collect();
        let drawn: Vec<&str> = (texts.iter())
            .filter_map(|text| own.iter().find(|&&name| name == text).copied())
            .collect();
        assert_eq!(drawn, own, "in the order they registered");
        let set = |x: f32| Edit {
            component: "Transform".to_owned(),
            path: "translation.x".to_owned(),
            value: Value::F64(f64::from(x)),
        };
        for x in [5.0, 6.0] {
            game.frame();
            time += 1.0 / 60.0;
            frame(&mut inspector, &ctx, time, |pass| {
                pass.sets.push(set(x));
                pass.cues.held = true;
            });
        }
        let edit = format!("set `Transform.translation.x` of {hero_id}");
        until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |pass| {
                pass.cues.released = true;
            },
            |_, game| x(game, hero) == 6.0,
        );
        until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |_| {},
            |_, _| true,
        );
        let labels = |inspector: &Inspector| {
            let remote = inspector.remote.as_ref().expect("remote");
            remote.pending(None).undo
        };
        let start = Instant::now();
        while labels(&inspector).as_deref() != Some(edit.as_str()) {
            assert!(
                start.elapsed() < DEADLINE,
                "the Edit menu never named the edit"
            );
            until(
                &mut inspector,
                &mut game,
                &ctx,
                &mut time,
                |_| {},
                |_, _| true,
            );
        }
        until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |pass| {
                pass.chosen = Some(Step::Undo);
            },
            |_, game| x(game, hero) == 0.0,
        );
        game.cx.world_mut().despawn(kid).expect("alive");
        until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |_| {},
            |texts, _| has(texts, "1 entity"),
        );
        let texts = until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |pass| {
                pass.operations.push(empty(None));
            },
            |texts, _| {
                texts
                    .iter()
                    .any(|text| text.starts_with("Empty Entity, entity "))
            },
        );
        assert_ne!(inspector.picked, Some(hero_id), "{texts:?}");
        assert_eq!(game.cx.world().entities(None).expect("all").len(), 2);
        let made = Transform {
            translation: DVec3::new(0.0, 3.0, 0.0),
            ..Transform::IDENTITY
        };
        inspector.link().create(vec![
            ("Name".into(), called("Rock").to_value()),
            ("Transform".into(), made.to_value()),
        ]);
        until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |_| {},
            |texts, _| texts.iter().any(|text| text.starts_with("Rock, entity ")),
        );
        let rock = inspector.picked.expect("picked");
        let world = game.cx.world();
        let placed = world
            .entity(rock)
            .and_then(|rock| world.get::<Transform>(rock));
        assert_eq!(placed, Some(&made));
        // A component it lacks: the sprite's color.
        inspector
            .link()
            .set(rock, "Sprite", "color", Value::Vec4(Vec4::ONE));
        let refused = |text: &String| text.contains("has no `Sprite`");
        until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |_| {},
            |texts, _| texts.iter().any(refused),
        );
        assert!(inspector.refusals.is_empty());
        let nameless = game.cx.world_mut().spawn(Transform::IDENTITY);
        let nameless = id(game.cx.world(), nameless);
        until(
            &mut inspector,
            &mut game,
            &ctx,
            &mut time,
            |_| {},
            |texts, _| has(texts, "Entity"),
        );
        // The hero is away from the origin, turned and scaled. The rock stays clear as its child.
        let away = Transform {
            translation: DVec3::new(10.0, 0.0, -2.0),
            rotation: Quat::from_rotation_z(0.5),
            scale: Vec3::splat(2.0),
        };
        game.cx.world_mut().insert(hero, away).expect("alive");
        // The rock is renamed, made the hero's last child, and made a root again, kept in place in
        // the world. The nameless entity is named. Each step waits until the game takes it.
        let entity = |game: &Game, id| game.cx.world().entity(id).expect("alive");
        let name = |game: &Game, id| game.cx.world().get::<Name>(entity(game, id)).cloned();
        let parent = |game: &Game, id| game.cx.world().parent(entity(game, id)).expect("alive");
        let kept = |game: &Game| {
            let global = game
                .cx
                .world()
                .global_transform(entity(game, rock))
                .expect("alive");
            let at = global.matrix.translation;
            at.abs_diff_eq(made.translation, 1e-4)
        };
        let mut operate = |command: Command, done: &dyn Fn(&Game) -> bool| {
            let give = |pass: &mut Pass| pass.operations.push(command);
            until(
                &mut inspector,
                &mut game,
                &ctx,
                &mut time,
                give,
                |_, game| done(game),
            );
        };
        let stone = Command::Rename(rock, "Stone".to_owned());
        operate(stone, &|game| name(game, rock) == Some(called("Stone")));
        let under = Command::Reparent(rock, Some(hero_id));
        operate(under, &|game| {
            parent(game, rock) == Some(hero) && kept(game)
        });
        operate(Command::Reparent(rock, None), &|game| {
            parent(game, rock).is_none() && kept(game)
        });
        let found = Command::Rename(nameless, "Found".to_owned());
        operate(found, &|game| name(game, nameless) == Some(called("Found")));
    }
}

/// A Mac keyboard's delete key, Backspace, deletes like Delete while the Entities panel has the
/// keys. The link's delete deletes every entity picked as the next pass starts, as one edit.
#[test]
fn backspace_and_the_links_delete_delete_the_picked() {
    let mut world = creating();
    let [a, b, c] = ["a", "b", "c"].map(|name| world.spawn((called(name), Transform::IDENTITY)));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let link = inspector.link();
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            texts = frame(inspector, world, &ctx, time, events).0;
        }
        texts
    };
    let texts = run(&mut inspector, &mut world, Vec::new());
    let row = in_entities(&texts, "a").center();
    run(&mut inspector, &mut world, click(Primary, row));
    run(&mut inspector, &mut world, press(egui::Key::Backspace));
    assert!(!world.contains(a), "deleted");
    link.pick_all(&[id(&world, b), id(&world, c)]);
    link.delete();
    assert_eq!(link.deletes(), 1);
    run(&mut inspector, &mut world, Vec::new());
    assert!(!world.contains(b) && !world.contains(c), "both deleted");
    assert_eq!(link.deletes(), 0, "sent");
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    let alive = |world: &World| world.entities(None).expect("every entity").len();
    assert_eq!(alive(&world), 2, "one undo");
    // With nothing picked alive, the link's delete deletes nothing.
    link.pick(None);
    link.delete();
    run(&mut inspector, &mut world, Vec::new());
    assert_eq!(alive(&world), 2);
}

/// While another layer has the Inspector's keys, as an editor's view in Play does, Ctrl+D
/// (Cmd+D) and Ctrl+Z (Cmd+Z) do nothing. They act once the keys come back.
#[test]
fn left_keys_neither_duplicate_nor_undo() {
    let mut world = creating();
    let entity = world.spawn((called("a"), Transform::IDENTITY));
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let link = inspector.link();
    inspector.pick(id(&world, entity));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        for events in [events, Vec::new()] {
            time += 1.0;
            menu(inspector, world, &ctx, time, events);
        }
    };
    let alive = |world: &World| world.entities(None).expect("every entity").len();
    let duplicate = shortcut(egui::Key::D, false);
    run(&mut inspector, &mut world, duplicate.clone());
    assert_eq!(alive(&world), 2, "duplicated");
    link.leave_keys(true);
    run(&mut inspector, &mut world, duplicate);
    assert_eq!(alive(&world), 2, "duplicate ignored");
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(alive(&world), 2, "undo ignored");
    assert_eq!(link.stepped(), 0);
    link.leave_keys(false);
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    assert_eq!(alive(&world), 1, "undone");
    assert!(world.contains(entity));
    assert_eq!(link.stepped(), 1);
}

/// The Entity menu's Create Entity makes a light, a camera, a sprite, a text, a particle emitter
/// or a body, each named for what it is. A root goes where the link last said, a child where its
/// parent is. A preset of a type the world lacks makes nothing, and says why.
#[test]
fn create_entity_makes_presets_where_the_link_says() {
    let mut world = creating();
    world.register::<Light>().expect("registered");
    world.register::<Camera>().expect("registered");
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    let link = inspector.link();
    let at = DVec3::new(3.0, -2.0, 7.5);
    link.create_at(Some(at));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut texts = Vec::new();
        for events in [events, Vec::new()] {
            time += 1.0;
            texts = menu(inspector, world, &ctx, time, events);
        }
        texts
    };
    let mut choose = |inspector: &mut Inspector, world: &mut World, submenu: &str, item: &str| {
        let texts = run(inspector, world, Vec::new());
        let opens = click(Primary, find(&texts, submenu, submenu).center());
        let opened = run(inspector, world, opens);
        let item = in_menu(&ctx, &opened, item);
        run(inspector, world, click(Primary, item));
    };
    choose(&mut inspector, &mut world, "Create Entity", "Point Light");
    let light = world.roots().next().expect("a root");
    assert_eq!(world.get::<Name>(light), Some(&called("Point Light")));
    let kind = world.get::<Light>(light).map(|light| light.kind);
    assert_eq!(kind, Some(LightKind::Point));
    let placed = world.get::<Transform>(light).expect("a transform");
    assert_eq!(placed.translation, at);
    assert_eq!(inspector.picked, Some(id(&world, light)), "picked");
    choose(&mut inspector, &mut world, "Create Child", "Camera");
    let children = world.children(light).expect("alive");
    let camera = children.into_iter().next().expect("a child");
    let primary = world.get::<Camera>(camera).map(|camera| camera.primary);
    assert_eq!(primary, Some(false), "a camera the view doesn't use yet");
    let placed = world.get::<Transform>(camera).expect("a transform");
    assert_eq!(placed.translation, DVec3::ZERO, "where its parent is");
    // The world has no sprite: Sprite makes nothing.
    let alive = |world: &World| world.entities(None).expect("every entity").len();
    let before = alive(&world);
    choose(&mut inspector, &mut world, "Create Entity", "Sprite");
    assert_eq!(alive(&world), before);
    let body = Preset::Body.create(&world, None, at);
    let refused = body.err().expect("no rigid body's type");
    assert!(refused.contains("RigidBody3D"), "{refused}");
}

/// A component's menu copies it. Paste Component Values sets it, whole, on every picked entity
/// with that component, as one edit, and an undo takes the edit back. A copy outlives the pick.
#[test]
fn a_components_values_are_copied_and_pasted_onto_the_picked() {
    let mut world = World::default();
    let color = Vec4::new(0.5, 0.25, 1.0, 1.0);
    let copied = Sprite {
        color,
        ..Sprite::default()
    };
    let from = world.spawn((Transform::IDENTITY, copied));
    let [to, also] = [(); 2].map(|()| world.spawn((Transform::IDENTITY, Sprite::default())));
    let without = world.spawn(Transform::IDENTITY);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(id(&world, from));
    let mut time = 0.0;
    let mut run = |inspector: &mut Inspector, world: &mut World, events| {
        let mut shapes = Vec::new();
        for events in [events, Vec::new(), Vec::new()] {
            time += 1.0;
            shapes = frame_shapes(inspector, world, &ctx, time, events, true).0;
        }
        (texts_in(&shapes), find_menus(&shapes))
    };
    let mut choose = |inspector: &mut Inspector, world: &mut World, item: &str| {
        let (texts, menus) = run(inspector, world, Vec::new());
        let (button, _) = menu_on(&menus, find(&texts, "Sprite", "Sprite"));
        let (texts, _) = run(inspector, world, click(Primary, button.center()));
        run(
            inspector,
            world,
            click(Primary, in_menu(&ctx, &texts, item)),
        );
    };
    choose(&mut inspector, &mut world, "Copy Component");
    let of = inspector.copied.as_ref().map(|(of, _)| of.as_str());
    assert_eq!(of, Some("Sprite"));
    let picks = [without, also, to].map(|entity| id(&world, entity));
    inspector.pick_all(picks);
    choose(&mut inspector, &mut world, "Paste Component Values");
    for entity in [to, also] {
        assert_eq!(world.get::<Sprite>(entity), Some(&copied), "pasted");
    }
    assert!(world.get::<Sprite>(without).is_none(), "none given");
    assert_eq!(logged(&world), 1, "one edit");
    run(&mut inspector, &mut world, shortcut(egui::Key::Z, false));
    for entity in [to, also] {
        let sprite = world.get::<Sprite>(entity);
        assert_eq!(sprite, Some(&Sprite::default()), "undone");
    }
}

/// While a copy plays, the Inspector panel says how edits go: kept in the world as edited, or
/// only the copy's. Stopped, it says nothing of it.
#[test]
fn the_inspector_says_how_edits_go_while_a_copy_plays() {
    let world = World::default();
    let ctx = crate::egui_context();
    let inspector = Inspector::default();
    let kept = "Playing: edits are kept in the world as edited, and Stop keeps them";
    let only = "Playing: edits change only the copy that plays, and Stop drops them";
    for (play, said) in [
        (Play::Stopped, None),
        (Play::Kept, Some(kept)),
        (Play::CopyOnly, Some(only)),
    ] {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut pass = Pass::default();
            let pending = pending(&inspector, &world);
            inspector.inspect(&world, ui, &mut pass, &pending, play);
        });
        output.textures_delta.clear();
        let texts = texts_in(&output.shapes);
        for line in [kept, only] {
            let shown = texts.iter().any(|(text, _)| text == line);
            assert_eq!(shown, said == Some(line), "{play:?}: {line}");
        }
    }
}

/// Local Inspector forwards `Play::CopyOnly` into `Authored::play_only`, keeps Undo/Redo
/// non-play, and seals any open gesture when `Play` flips.
#[test]
fn local_inspector_marks_copy_only_edits_and_seals_on_flip() {
    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let picked = id(&world, entity);
    let mut inspector = Inspector::default();
    let link = inspector.link();
    let mut authored = Authored::default();

    // Start a gesture while Play::CopyOnly is active.
    link.playing(Play::CopyOnly);
    link.set(picked, "Transform", "translation.x", Value::F64(1.0));
    inspector.queue(&world, Pass::default(), &mut authored);
    let first = authored.take_edits();
    assert_eq!(first.len(), 1);
    assert!(first[0].2, "CopyOnly set marked play-only");
    let g1 = match &first[0].1 {
        edits::Edit::Amend { gesture, .. } => *gesture,
        other => panic!("expected Amend, got {other:?}"),
    };

    // Undo in CopyOnly mode is still non-play (`play = false`).
    inspector.queue(
        &world,
        Pass {
            chosen: Some(Step::Undo),
            ..Pass::default()
        },
        &mut authored,
    );
    let undo_edits = authored.take_edits();
    assert_eq!(undo_edits.len(), 1);
    assert!(matches!(undo_edits[0].1, edits::Edit::Undo { .. }));
    assert!(!undo_edits[0].2, "Undo must not be marked play-only");

    // Start another CopyOnly gesture, then flip to Play::Kept without sealing: must seal!
    link.set(picked, "Transform", "translation.x", Value::F64(2.0));
    inspector.queue(&world, Pass::default(), &mut authored);
    let before_flip = authored.take_edits();
    let g2 = match &before_flip[0].1 {
        edits::Edit::Amend { gesture, .. } => *gesture,
        other => panic!("expected Amend, got {other:?}"),
    };
    assert_ne!(g2, g1);
    assert!(before_flip[0].2);

    link.playing(Play::Kept);
    link.set(picked, "Transform", "translation.x", Value::F64(3.0));
    inspector.queue(&world, Pass::default(), &mut authored);
    let after_flip = authored.take_edits();
    assert_eq!(after_flip.len(), 1);
    assert!(!after_flip[0].2, "Kept edit not play-only");
    let g3 = match &after_flip[0].1 {
        edits::Edit::Amend { gesture, .. } => *gesture,
        other => panic!("expected Amend, got {other:?}"),
    };
    assert_ne!(g3, g2, "flipping Play mode must seal the open gesture");
}

/// Single-axis rotation edits emit `rotation.x`/`y`/`z` in radians so concurrent simulation spins
/// on other axes are preserved, and `Option`/`Enum` widgets emit inner paths.
#[test]
fn single_axis_rotation_and_option_enum_inner_paths_emit_granular_edits() {
    let mut world = World::default();
    let spin_start = Quat::from_euler(EulerRot::ZYX, 0.4, 0.2, 0.1).normalize();
    let entity = world.spawn((
        Transform {
            rotation: spin_start,
            ..Transform::IDENTITY
        },
        Everything {
            maybe: Some(Inner {
                level: 2,
                name: "kept".to_owned(),
            }),
            form: Form::Box {
                size: Vec2::new(1.0, 2.0),
                turn: 0.5,
            },
            ..everything()
        },
    ));
    let picked = id(&world, entity);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(picked);

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 4000.0));
    let mut time = 0.0;
    let step =
        |inspector: &mut Inspector, world: &World, time: &mut f64, events: Vec<egui::Event>| {
            *time += 1.0;
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(*time),
                events,
                ..egui::RawInput::default()
            };
            let mut pass = Pass::default();
            let mut output = ctx.run_ui(input, |ui| {
                panels(inspector, world, ui, &mut pass);
            });
            output.textures_delta.clear();
            (texts_in(&output.shapes), pass)
        };
    let run_type = |inspector: &mut Inspector,
                    world: &World,
                    time: &mut f64,
                    shown: &[(String, egui::Rect)],
                    anchor: &[&str],
                    typed: &str| {
        let at = beside(shown, find_after(shown, anchor));
        let mut captured = Vec::new();
        for evs in [
            click(Primary, at),
            Vec::new(),
            vec![egui::Event::Text(typed.to_owned())],
            Vec::new(),
            enter(),
            Vec::new(),
        ] {
            let (_, pass) = step(inspector, world, time, evs);
            captured.extend(pass.sets);
        }
        captured
    };

    // Warm up layout.
    let mut shown = Vec::new();
    for _ in 0..3 {
        shown = step(&mut inspector, &world, &mut time, Vec::new()).0;
    }

    // 1. Editing rotation's X emits `rotation.x` (not whole `rotation`), so if the simulation
    // spins Z before the edit applies, Z stays spun!
    let rot_sets = run_type(
        &mut inspector,
        &world,
        &mut time,
        &shown,
        &["rotation", "X"],
        "0",
    );
    let rot_set = rot_sets
        .iter()
        .find(|s| s.component == "Transform" && s.path == "rotation.x")
        .unwrap_or_else(|| panic!("expected Transform.rotation.x edit, got {rot_sets:?}"));
    assert_eq!(rot_set.value, Value::F32(0.0));
    assert!(
        rot_sets.iter().all(|s| s.path != "rotation"),
        "must not emit whole rotation: {rot_sets:?}"
    );

    // Simulate the entity spinning on Z while the edit was in flight!
    world
        .get_mut::<Transform>(entity)
        .expect("transform")
        .rotation = Quat::from_euler(EulerRot::ZYX, 1.2, 0.2, 0.1).normalize();
    let mut pass = Pass::default();
    pass.sets.push(rot_set.clone());
    let mut authored = Authored::default();
    inspector.queue(&world, pass, &mut authored);
    let mut authors = edits::Authors::default();
    for (_, edit) in authored.edits.drain(..) {
        authors.edit(&mut world, edit).expect("apply rotation.x");
    }
    let (z, y, x) = world
        .get::<Transform>(entity)
        .expect("transform")
        .rotation
        .to_euler(EulerRot::ZYX);
    assert!(x.abs() < 1e-5, "x reset to 0: {x}");
    assert!((y - 0.2).abs() < 1e-5, "y preserved: {y}");
    assert!((z - 1.2).abs() < 1e-5, "spun z preserved: {z}");

    // 2. Editing `maybe.level` inside Some(Inner) emits `maybe.level` (not whole `maybe`).
    shown = step(&mut inspector, &world, &mut time, Vec::new()).0;
    let opt_sets = run_type(
        &mut inspector,
        &world,
        &mut time,
        &shown,
        &["maybe", "level"],
        "1",
    );
    assert!(
        opt_sets
            .iter()
            .any(|s| s.component == "Everything" && s.path == "maybe.level"),
        "expected Everything.maybe.level edit, got {opt_sets:?}"
    );
    assert!(
        opt_sets.iter().all(|s| s.path != "maybe"),
        "must not emit whole maybe: {opt_sets:?}"
    );

    // 3. Editing `form.turn` inside Form::Box emits `form.Box.turn` (not whole `form`).
    shown = step(&mut inspector, &world, &mut time, Vec::new()).0;
    let enum_sets = run_type(
        &mut inspector,
        &world,
        &mut time,
        &shown,
        &["form", "turn"],
        "90",
    );
    assert!(
        enum_sets
            .iter()
            .any(|s| s.component == "Everything" && s.path == "form.Box.turn"),
        "expected Everything.form.Box.turn edit, got {enum_sets:?}"
    );
    assert!(
        enum_sets.iter().all(|s| s.path != "form"),
        "must not emit whole form: {enum_sets:?}"
    );

    // `links_field` accepts Euler, Option, and Enum inner paths while still refusing bare
    // variants, whole structs, and invalid axes.
    let types = world.types();
    let ok = |comp: &str, path: &str| {
        links_field(
            types,
            &Edit {
                component: comp.to_owned(),
                path: path.to_owned(),
                value: Value::Bool(false),
            },
        )
    };
    assert!(ok("Transform", "rotation.x"));
    assert!(ok("Transform", "rotation.z"));
    assert!(ok("Everything", "maybe.level"));
    assert!(ok("Everything", "form.Box.size.x"));
    assert!(ok("Everything", "form.Circle.0"));
    assert!(!ok("Transform", "rotation.w"));
    assert!(!ok("Everything", "inner"));
    assert!(!ok("Everything", "form.Box"));
    assert!(!ok("Everything", ""));
}

/// When `Inspected::component` returns `Err`, the Inspector panel renders
/// `"Can't read `<name>`: <error>"` instead of a bare error string.
#[test]
fn unreadable_component_shows_can_t_read_heading() {
    struct Failing(World, EntityId);
    impl Inspected for Failing {
        fn types(&self) -> &crate::reflect::Types {
            self.0.types()
        }
        fn component_types(&self) -> Box<dyn Iterator<Item = &str> + '_> {
            Inspected::component_types(&self.0)
        }
        fn alive(&self, id: EntityId) -> Option<bool> {
            Inspected::alive(&self.0, id)
        }
        fn name(&self, id: EntityId) -> Option<String> {
            Inspected::name(&self.0, id)
        }
        fn parent(&self, id: EntityId) -> Option<EntityId> {
            Inspected::parent(&self.0, id)
        }
        fn children(&self, id: EntityId) -> Box<dyn Iterator<Item = EntityId> + '_> {
            Inspected::children(&self.0, id)
        }
        fn components(&self, id: EntityId) -> Vec<&str> {
            Inspected::components(&self.0, id)
        }
        fn component(&self, id: EntityId, name: &str) -> Option<Result<Cow<'_, Value>, String>> {
            if id == self.1 && name == "Transform" {
                Some(Err("runtime pathless asset".to_owned()))
            } else {
                Inspected::component(&self.0, id, name)
            }
        }
        fn default_of(&self, name: &str) -> Result<Value, String> {
            Inspected::default_of(&self.0, name)
        }
        fn count(&self, with: Option<&str>) -> Result<usize, String> {
            Inspected::count(&self.0, with)
        }
        fn page(&self, with: Option<&str>, rows: std::ops::Range<usize>) -> Vec<EntityId> {
            Inspected::page(&self.0, with, rows)
        }
        fn roots(&self) -> usize {
            Inspected::roots(&self.0)
        }
        fn roots_page(&self, at: std::ops::Range<usize>) -> Vec<EntityId> {
            Inspected::roots_page(&self.0, at)
        }
        fn root_index(&self, id: EntityId) -> Option<usize> {
            Inspected::root_index(&self.0, id)
        }
        fn entity_label(&self, value: &Value) -> String {
            Inspected::entity_label(&self.0, value)
        }
        fn asset_label(&self, value: &Value) -> String {
            Inspected::asset_label(&self.0, value)
        }
        fn instance(&self, id: EntityId) -> Option<Cow<'_, gg_api::Instanced>> {
            Inspected::instance(&self.0, id)
        }
    }

    let mut world = World::default();
    let entity = world.spawn(Transform::IDENTITY);
    let picked = id(&world, entity);
    let failing = Failing(world, picked);
    let ctx = crate::egui_context();
    let mut inspector = Inspector::default();
    inspector.pick(picked);
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let mut pass = Pass::default();
        inspector.inspect(&failing, ui, &mut pass, &Pending::default(), Play::Stopped);
    });
    output.textures_delta.clear();
    let texts = texts_in(&output.shapes);
    assert!(
        texts
            .iter()
            .any(|(text, _)| text == "Can't read `Transform`: runtime pathless asset"),
        "{texts:?}"
    );
}
