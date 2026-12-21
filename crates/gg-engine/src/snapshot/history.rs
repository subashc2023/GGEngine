//! A local restart's undo history. No recorder or network session takes these logs.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{Run, Snapshot, shapes_for};
use crate::ecs::{Operation, SavedLogs, text_digest};
use crate::edits::{Authors, operation, operation_value};
use crate::layer::Edited;
use crate::reflect::{
    Shape, Type, Value,
    text::{self, Text},
};
use crate::{Context, Entity, World};

/// Bound the copy on the frame thread and the line on disk separately, across all authors.
const MOST_BYTES: usize = 8 << 20;

/// The held world's logs and the playing copy's entries that apply only to the copy.
type Held<T> = (T, Vec<(String, usize)>);

pub(crate) enum History {
    TooLarge,
    Taken {
        authors: Authors,
        held: Option<Held<Authors>>,
    },
}

#[derive(Serialize, Deserialize)]
struct Saved {
    current: SavedWorld,
    held: Option<Held<SavedWorld>>,
}

#[derive(Serialize, Deserialize)]
struct SavedWorld {
    shapes: BTreeMap<String, u64>,
    logs: SavedLogs,
}

impl History {
    /// Both copies carry their own marks. Their logs refer to the serial of the copy they go with.
    pub(crate) fn take(cx: &Context, copy: &World, run: &Run) -> Option<Self> {
        let authors = &cx.scene.authors;
        let world = cx.world();
        let held = cx.dev.edited.as_ref();
        if authors.entries(world) == 0 && held.is_none_or(|e| e.authors.entries(&e.world) == 0) {
            return None;
        }
        let _zone = gg_core::zone!();
        let size = |authors: &Authors, world: &World| {
            authors.logs(world).fold(0u64, |sum, (name, log)| {
                let author = size_of_val(log) + size_of::<String>() + size_of::<Option<u64>>();
                sum.saturating_add((author + name.len()) as u64)
                    .saturating_add(log.history_bytes(world))
            })
        };
        let mut bytes = size(authors, world);
        if let Some(held) = held {
            bytes = bytes.saturating_add(size(&held.authors, &held.world));
            for (name, _) in &held.played {
                bytes = bytes.saturating_add((name.len() + size_of::<(String, usize)>()) as u64);
            }
        }
        if bytes > MOST_BYTES as u64 {
            return Some(Self::TooLarge);
        }
        let held = match (held, run) {
            (Some(edited), Run::Held { world, .. }) => {
                let logs = edited.authors.copied(edited.world.serial(), world.serial());
                Some((logs, edited.played.clone()))
            }
            _ => None,
        };
        Some(Self::Taken {
            authors: authors.copied(world.serial(), copy.serial()),
            held,
        })
    }

    pub(super) fn write(&self, out: &mut String, world: &World, run: &Run) {
        let _zone = gg_core::zone!();
        out.push_str("history ");
        if let Some(saved) = self.saved(world, run)
            && let Ok(line) = serde_json::to_string(&saved)
            && line.len() <= MOST_BYTES
        {
            writeln!(out, "{:016x} {line}", text_digest(&line)).expect("a string takes any text");
        } else {
            out.push_str("omitted\n");
        }
    }

    fn saved(&self, world: &World, run: &Run) -> Option<Saved> {
        let Self::Taken { authors, held } = self else {
            return None;
        };
        let current = SavedWorld::capture(world, authors)?;
        let held = match (held, run) {
            (Some((authors, played)), Run::Held { world, .. }) => {
                Some((SavedWorld::capture(world, authors)?, played.clone()))
            }
            _ => None,
        };
        Some(Saved { current, held })
    }
}

impl Saved {
    fn read(bytes: &[u8]) -> Option<Self> {
        let (digest, line) = std::str::from_utf8(bytes).ok()?.split_once(' ')?;
        if line.len() > MOST_BYTES || u64::from_str_radix(digest, 16).ok()? != text_digest(line) {
            return None;
        }
        serde_json::from_str(line).ok()
    }
}

impl Snapshot {
    pub(crate) fn restore_history(
        &self,
        world: &mut World,
        edited: Option<&mut Edited>,
    ) -> Authors {
        let Some(bytes) = self.history.clone() else {
            return Authors::default();
        };
        let _zone = gg_core::zone!();
        let saved = Saved::read(&self.file[bytes]);
        let Some(saved) = saved.filter(|saved| saved.held.is_some() == edited.is_some()) else {
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path = %self.from,
                "The undo history is invalid or exceeds the snapshot limit of 8 MiB. The world starts with empty logs"
            );
            return Authors::default();
        };
        let current = saved.current.restore(world, &self.from);
        if let (Some((held, played)), Some(edited)) = (saved.held, edited) {
            edited.authors = held.restore(&mut edited.world, &self.from);
            // Truncating either stack also drops the copy-only positions outside it.
            let ranges: BTreeMap<_, _> = current
                .logs(world)
                .map(|(name, log)| {
                    let first = log.first();
                    (name, first..first + log.edits().len() + log.undone().len())
                })
                .collect();
            edited.played = played
                .into_iter()
                .filter(|(by, at)| {
                    ranges
                        .get(by.as_str())
                        .is_some_and(|kept| kept.contains(at))
                })
                .collect();
        }
        current
    }
}

impl SavedWorld {
    fn capture(world: &World, authors: &Authors) -> Option<Self> {
        let logs = SavedLogs::capture(world, authors.logs(world), MOST_BYTES, |op| {
            world.entity(op.entity()?)?;
            let value = operation_value(op);
            if !portable(world, &value) {
                return None;
            }
            let mut line = String::new();
            text::write(&mut line, &value, world);
            Some(line)
        })?;
        Some(Self {
            logs,
            shapes: shapes(world),
        })
    }

    fn restore(self, world: &mut World, path: &str) -> Authors {
        let same = matching(world, &self.shapes);
        let restored = self.logs.restore(world, |world, line| {
            let value = Text::parse(line, 1).ok()?.value(world);
            // A missing entity or asset must not silently become Dead or Opaque.
            let mut check = String::new();
            text::write(&mut check, &value, world);
            if check != line {
                return None;
            }
            let op = operation(&value).ok()?;
            world.entity(op.entity()?)?;
            let compatible = match &op {
                Operation::Set { component, .. }
                | Operation::Add { component, .. }
                | Operation::Remove { component, .. }
                | Operation::Revert { component, .. } => same.contains(component.as_ref()),
                Operation::Create { components, .. } => components
                    .iter()
                    .all(|(component, _)| same.contains(component.as_ref())),
                _ => true,
            };
            compatible.then_some(op)
        });
        let Some((logs, omitted)) = restored else {
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path, "The undo history is invalid. The world starts with empty logs"
            );
            return Authors::default();
        };
        if omitted > 0 {
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path,
                omitted,
                "Undo and redo stop at edits that need the previous world's slots, types or assets"
            );
        }
        Authors::restored(world, logs)
    }
}

fn portable(world: &World, value: &Value) -> bool {
    match value {
        Value::Entity(entity) => *entity == Entity::DEAD || world.contains(*entity),
        Value::EntityId(id) => world.entity(*id).is_some(),
        Value::Texture(texture) => world.assets().name(*texture).is_some(),
        Value::Option(Some(value)) => portable(world, value),
        Value::List(values) => values.iter().all(|value| portable(world, value)),
        Value::Struct(fields) | Value::Variant(_, fields) => {
            fields.iter().all(|(_, value)| portable(world, value))
        }
        _ => true,
    }
}

fn shapes(world: &World) -> BTreeMap<String, u64> {
    let types = world.types();
    shapes_for(types, types.iter().map(|(index, _)| index))
        .into_iter()
        .map(|(name, digest)| (name.to_owned(), digest))
        .collect()
}

/// Shapes name nested types by name, so a change in a nested type rules out its container too.
fn matching(world: &World, saved: &BTreeMap<String, u64>) -> HashSet<String> {
    let types = world.types();
    let mut same: HashSet<_> = shapes(world)
        .into_iter()
        .filter_map(|(name, digest)| (saved.get(&name) == Some(&digest)).then_some(name))
        .collect();
    loop {
        let before = same.len();
        for (_, info) in types.iter() {
            let accepts = |field: &crate::reflect::Field| {
                let mut ty = &field.ty;
                while let Type::Array(inner, _) | Type::List(inner) | Type::Option(inner) = ty {
                    ty = inner;
                }
                !matches!(ty, Type::Named(index) if !same.contains(types.info(*index).name.as_ref()))
            };
            let compatible = match &info.shape {
                Shape::Struct { fields, .. } => fields.iter().all(accepts),
                Shape::Enum(variants) => variants
                    .iter()
                    .flat_map(|variant| &variant.fields)
                    .all(accepts),
                Shape::Opaque => true,
            };
            if !compatible {
                same.remove(info.name.as_ref());
            }
        }
        if same.len() == before {
            return same;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edits::{Done, Edit};
    use crate::layer::{Offered, Stack};
    use crate::snapshot::{Of, Playback, write_paused};
    use crate::{EntityId, Transform};

    fn snapshot(cx: &Context) -> Snapshot {
        let run = match &cx.dev.edited {
            Some(held) => Run::Held {
                world: Box::new(held.world.clone()),
                scenes: held.scenes.clone(),
                open: held.open.clone(),
                ticks: held.ticks,
            },
            None => Run::Playing,
        };
        let world = cx.world().clone();
        let history = History::take(cx, &world, &run).expect("edits to keep");
        let of = Of {
            world: &world,
            scenes: &[],
            cached: &[],
            open: &cx.scene.scenes.open,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let playback = Playback {
            history: Some(&history),
            ..Playback::default()
        };
        let file = write_paused(&of, &run, playback, "Tested", &[], 4).expect("written");
        let snapshot = Snapshot::parse(file, "test".into(), "Tested").expect("read");
        assert!(snapshot.history.is_some());
        snapshot
    }

    fn set_x(author: &str, entity: EntityId, x: f64) -> Edit {
        Edit::Apply {
            author: author.into(),
            operations: vec![Operation::Set {
                entity,
                component: "Transform".into(),
                path: "translation.x".into(),
                value: Value::F64(x),
            }],
        }
    }

    fn undo(author: &str) -> Edit {
        Edit::Undo {
            author: author.into(),
            force: false,
        }
    }

    fn x(cx: &Context, id: EntityId) -> f64 {
        let entity = cx.world().entity(id).expect("alive");
        cx.world()
            .get::<Transform>(entity)
            .expect("transform")
            .translation
            .x
    }

    fn offer(stack: &mut Stack, cx: &mut Context, edit: Edit, play: bool) -> gg_core::Result<Done> {
        let Offered::Now(result) = stack.offer(cx, edit, play) else {
            unreachable!("a local run applies edits immediately")
        };
        result
    }

    #[test]
    fn a_restart_keeps_both_stacks_field_ownership_and_the_copy_only_edits() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let entity = cx.world_mut().spawn(Transform::IDENTITY);
        let id = cx.world().id(entity).expect("alive");
        stack.attach(&mut cx).expect("attached");
        offer(&mut stack, &mut cx, set_x("a", id, 1.0), false).expect("a");
        offer(&mut stack, &mut cx, set_x("b", id, 2.0), false).expect("b");
        stack.play(&mut cx, 0);
        // An identical copy-only edit must never step the shared one.
        offer(&mut stack, &mut cx, set_x("b", id, 2.0), true).expect("b");
        offer(&mut stack, &mut cx, undo("b"), false).expect("undone");
        let saved = snapshot(&cx);

        let mut stack = Stack::default();
        let mut cx = Context::seeded(2);
        stack.restore(&mut cx, &saved, true).expect("restored");
        let redo = Edit::Redo {
            author: "b".into(),
            force: false,
        };
        let redone = offer(&mut stack, &mut cx, redo, false).expect("redone");
        assert!(matches!(redone, Done::Stepped(Some(_))));
        assert!(stack.take_not_kept().is_none());
        offer(&mut stack, &mut cx, undo("b"), false).expect("copy undo");
        assert!(stack.take_not_kept().is_none());
        let refused = offer(&mut stack, &mut cx, undo("a"), false).expect_err("over b");
        assert_eq!(refused.code(), "ops.overwrites");
        assert!(refused.to_string().contains("`b`"));
        assert_eq!(x(&cx, id), 2.0);
        assert_eq!(stack.stop(&mut cx), Some(0));
        assert_eq!(x(&cx, id), 2.0);
        offer(&mut stack, &mut cx, undo("b"), false).expect("b");
        assert_eq!(x(&cx, id), 1.0);
        offer(&mut stack, &mut cx, undo("a"), false).expect("a");
        assert_eq!(x(&cx, id), 0.0);
    }

    #[derive(Clone, crate::Component)]
    #[reflect(name = "Data")]
    struct Before {
        value: i32,
    }

    #[derive(Clone, crate::Component)]
    #[reflect(name = "Data")]
    struct After {
        value: i64,
    }

    #[test]
    fn a_changed_component_ends_history_at_the_whole_edit_and_keeps_newer_ones() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let entity = cx
            .world_mut()
            .spawn((Transform::IDENTITY, Before { value: 5 }));
        let id = cx.world().id(entity).expect("alive");
        stack.attach(&mut cx).expect("attached");
        stack.edit(&mut cx, set_x("a", id, 1.0)).expect("first");
        let mut mixed = set_x("a", id, 2.0);
        if let Edit::Apply { operations, .. } = &mut mixed {
            operations.push(Operation::Set {
                entity: id,
                component: "Data".into(),
                path: "value".into(),
                value: Value::Int(7),
            });
        }
        stack.edit(&mut cx, mixed).expect("mixed");
        stack.edit(&mut cx, set_x("a", id, 3.0)).expect("last");
        let saved = snapshot(&cx);

        let mut stack = Stack::default();
        let mut cx = Context::seeded(2);
        cx.world_mut().register::<After>().expect("Data");
        stack.restore(&mut cx, &saved, true).expect("restored");
        assert_eq!(x(&cx, id), 3.0);
        stack.edit(&mut cx, undo("a")).expect("last");
        assert_eq!(x(&cx, id), 2.0);
        assert_eq!(
            stack.edit(&mut cx, undo("a")).expect("mixed"),
            Done::Stepped(None)
        );
        assert_eq!(x(&cx, id), 2.0);
        let refused = Snapshot::sent(saved.file, "peer".into(), "Tested")
            .err()
            .expect("local history");
        assert_eq!(refused.code(), "snapshot.format");
    }

    #[test]
    fn damaged_history_starts_over_without_losing_the_world() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let entity = cx.world_mut().spawn(Transform::IDENTITY);
        let id = cx.world().id(entity).expect("alive");
        stack.attach(&mut cx).expect("attached");
        stack.edit(&mut cx, set_x("agent", id, 2.0)).expect("edit");
        let mut saved = snapshot(&cx);
        let bytes = &mut saved.file[saved.history.clone().expect("history")];
        // This change alone would give another author the edits, leaving valid JSON.
        let at = bytes
            .windows(5)
            .position(|word| word == b"agent")
            .expect("author");
        bytes[at] = b'b';
        let mut stack = Stack::default();
        let mut cx = Context::seeded(2);
        stack.restore(&mut cx, &saved, true).expect("restored");
        assert_eq!(x(&cx, id), 2.0);
        assert_eq!(cx.scene.authors.entries(cx.world()), 0);
    }

    #[derive(Clone, crate::Component)]
    struct PointsAt {
        target: Entity,
    }

    #[test]
    fn an_inverse_resolves_nested_entity_values_by_id_in_the_loaded_world() {
        let mut world = World::seeded(3);
        world.spawn(Transform::IDENTITY);
        let target = world.spawn(Transform::IDENTITY);
        let holder = world.spawn(PointsAt { target });
        let mut authors = Authors::default();
        let operation = Operation::Set {
            entity: world.id(holder).expect("holder"),
            component: "PointsAt".into(),
            path: "target".into(),
            value: Value::Entity(Entity::DEAD),
        };
        let edit = Edit::Apply {
            author: "a".into(),
            operations: vec![operation],
        };
        authors.edit(&mut world, edit).expect("cleared");
        let history = SavedWorld::capture(&world, &authors).expect("history");

        let mut loaded = World::seeded(3);
        let filler = loaded.spawn(Transform::IDENTITY);
        loaded.despawn(filler).expect("free slot");
        let now = loaded.spawn(Transform::IDENTITY);
        let holder = loaded.spawn(PointsAt {
            target: Entity::DEAD,
        });
        assert_eq!(world.id(target), loaded.id(now));
        assert_ne!(target, now);
        let mut authors = history.restore(&mut loaded, "test");
        authors.edit(&mut loaded, undo("a")).expect("undone");
        assert_eq!(
            loaded.get::<PointsAt>(holder).expect("reference").target,
            now
        );
    }

    #[test]
    fn a_restart_and_log_eviction_drop_play_markers_with_their_edits() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let target = cx.world_mut().spawn(Transform::IDENTITY);
        let id = cx.world().id(target).expect("target");
        stack.attach(&mut cx).expect("attached");
        stack.play(&mut cx, 0);
        let apply = |operation| Edit::Apply {
            author: "a".into(),
            operations: vec![operation],
        };
        let create = || {
            apply(Operation::Create {
                entity: None,
                parent: None,
                components: vec![],
            })
        };
        let Done::Applied(ids) = offer(&mut stack, &mut cx, create(), true).expect("create") else {
            unreachable!("applied")
        };
        let delete = apply(Operation::Delete { entity: ids[0] });
        offer(&mut stack, &mut cx, delete, true).expect("delete");
        let Done::Applied(ids) = offer(&mut stack, &mut cx, create(), true).expect("create") else {
            unreachable!("applied")
        };
        let saved = snapshot(&cx);

        let mut stack = Stack::default();
        let mut cx = Context::seeded(2);
        stack.restore(&mut cx, &saved, true).expect("restored");
        assert_eq!(
            cx.dev.edited.as_ref().expect("held").played,
            [("a".into(), 2)]
        );
        offer(&mut stack, &mut cx, undo("a"), false).expect("undo create");
        assert!(cx.world().entity(ids[0]).is_none());
        assert_eq!(
            offer(&mut stack, &mut cx, undo("a"), false).expect("boundary"),
            Done::Stepped(None)
        );
        for i in 0..1_001 {
            offer(&mut stack, &mut cx, set_x("a", id, f64::from(i)), i == 0).expect("set");
        }
        assert!(cx.dev.edited.as_ref().expect("held").played.is_empty());
    }
}
