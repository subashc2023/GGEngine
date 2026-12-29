//! A local restart's undo history. No recorder or network session takes these logs.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use gg_world::WorldInternal;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{Run, Snapshot};
use crate::ecs::{Opaque, RestoredLogs, SavedLogs, text_digest};
use crate::edits::{Authors, operation, operation_value};
use crate::layer::Edited;
use crate::reflect::Value;
use crate::reflect::text::{self, Text};
use crate::scene_files::Open;
use crate::{Context, EntityId, Prefab, World};

/// Bound the copy on the frame thread and the line on disk separately, across all authors.
pub(crate) const MOST_BYTES: usize = 8 << 20;

/// What each of `worlds` worlds' histories may take of a snapshot, all alike: their share of the
/// room, less a sixteenth for what isn't counted, which is the logs' heads, `played` and `made`.
pub(super) fn share(worlds: usize) -> usize {
    (MOST_BYTES - MOST_BYTES / 16) / worlds
}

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

/// One world's logs and field marks, for another world with the same entities.
#[derive(Serialize, Deserialize)]
pub(crate) struct SavedWorld {
    logs: SavedLogs,
    /// The entities the open scene owns that only the logs can bring back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    made: Vec<u64>,
}

impl History {
    /// Both copies carry their own marks. Their logs refer to the serial of the copy they go with.
    ///
    /// The kept scenes' logs count too, but go along with their worlds
    /// ([`KeptScene::copied`](crate::layer::KeptScene::copied)).
    pub(crate) fn take(cx: &Context, copy: &World, run: &Run) -> Option<Self> {
        let authors = &cx.scene.authors;
        let world = cx.world();
        let held = cx.dev.edited.as_ref();
        let kept = cx.dev.kept.iter().map(|kept| (&kept.authors, &kept.world));
        let all = (held.iter().map(|held| (&held.authors, &held.world))).chain(kept);
        let all = all.chain([(authors, world)]);
        if (all.clone()).all(|(authors, world)| authors.entries(world) == 0) {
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
        let mut bytes = all.fold(0u64, |sum, (authors, world)| {
            sum.saturating_add(size(authors, world))
        });
        if let Some(held) = held {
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

    /// Adds the prefabs of the instances that its logs may link again or put back to `linked`.
    pub(super) fn linked_prefabs(&self, world: &World, run: &Run, linked: &mut HashSet<Prefab>) {
        let Self::Taken { authors, held } = self else {
            return;
        };
        for (_, log) in authors.logs(world) {
            log.linked_prefabs(world, linked);
        }
        if let (Some((authors, _)), Run::Held { world, .. }) = (held, run) {
            for (_, log) in authors.logs(world) {
                log.linked_prefabs(world, linked);
            }
        }
    }

    /// Writes the `history` line, with `room` bytes for each world's.
    pub(super) fn write(
        &self,
        out: &mut String,
        world: &World,
        open: &Open,
        run: &Run,
        room: usize,
    ) {
        let _zone = gg_core::zone!();
        out.push_str("history ");
        if let Some(saved) = self.saved(world, open, run, room)
            && let Ok(line) = serde_json::to_string(&saved)
            && line.len() <= MOST_BYTES
        {
            writeln!(out, "{:016x} {line}", text_digest(&line)).expect("a string takes any text");
        } else {
            out.push_str("omitted\n");
        }
    }

    fn saved(&self, world: &World, open: &Open, run: &Run, room: usize) -> Option<Saved> {
        let Self::Taken { authors, held } = self else {
            return None;
        };
        let current = SavedWorld::capture(world, authors, open, room, false)?;
        let held = match (held, run) {
            (Some((authors, played)), Run::Held { world, open, .. }) => {
                let held = SavedWorld::capture(world, authors, open, room, false)?;
                Some((held, played.clone()))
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
        open: &mut Open,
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
        let current = self.restore_logs(saved.current, world, open);
        if let (Some((held, played)), Some(edited)) = (saved.held, edited) {
            edited.authors = self.restore_logs(held, &mut edited.world, &mut edited.open);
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

impl Snapshot {
    /// Restores a world's logs as [`load`](Self::load) restored the world: what's opaque comes back
    /// alike, and textures go by the snapshot's names.
    pub(super) fn restore_logs(
        &self,
        saved: SavedWorld,
        world: &mut World,
        open: &mut Open,
    ) -> Authors {
        let (same, draws) = self.matched(world, false);
        let remap;
        let opaque = match draws {
            Some(draws) => {
                remap = move |draw| draws.restore(draw);
                Opaque::Draws(&remap)
            }
            None => Opaque::from(same),
        };
        let own = self.share_named(world);
        let authors = saved.restore(world, opaque, open, &self.from);
        world.share_assets(&own);
        authors
    }
}

impl SavedWorld {
    /// Takes about `budget` bytes at most. `moved` as [`SavedLogs::capture`] has it. `None` if the
    /// marks alone take more.
    pub(crate) fn capture(
        world: &World,
        authors: &Authors,
        open: &Open,
        budget: usize,
        moved: bool,
    ) -> Option<Self> {
        let logs = SavedLogs::capture(world, authors.logs(world), budget, moved, |op| {
            let value = operation_value(op);
            let mut line = String::new();
            text::write(&mut line, &value, world);
            let why = unnamed(world, &value)
                .then(|| "it holds a texture that no other run can name".to_owned());
            (line, why)
        })?;
        Some(Self {
            logs,
            made: open.kept_gone(world).iter().map(|id| id.get()).collect(),
        })
    }

    pub(crate) fn restore(
        self,
        world: &mut World,
        opaque: Opaque<'_>,
        open: &mut Open,
        path: &str,
    ) -> Authors {
        let restored = self.logs.restore(world, opaque, |world, line| {
            let value = Text::parse(line, 1).ok()?.edit_value(world);
            // An asset the run lacks reads as `Opaque`, which must not pass for what was there.
            let mut now = String::new();
            text::write(&mut now, &value, world);
            let why =
                (now != line).then(|| "it names an asset the game doesn't have now".to_owned());
            Some((operation(&value).ok()?, why))
        });
        let Some(restored) = restored else {
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path, "The undo history is invalid. The world starts with empty logs"
            );
            return Authors::default();
        };
        let RestoredLogs {
            logs,
            omitted,
            lost,
        } = restored;
        if omitted > 0 {
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path,
                omitted,
                "The oldest edits are past undo or redo: the undo history had no room for them, or \
                 they came before a scene change"
            );
        }
        if lost > 0 {
            warn!(
                code = gg_world::codes::SNAPSHOT_CHANGED.as_str(),
                path,
                lost,
                "Some edits can't be undone or redone, as the restart couldn't keep what that \
                 needs: an undo or redo that reaches one says why, and drops it"
            );
        }
        // The open scene owns them again, so a save writes one that an undo brings back.
        let made = self.made.into_iter().filter_map(EntityId::new);
        open.made.extend(made.filter(|&id| world.keeps_id(id)));
        open.made.sort_unstable();
        open.made.dedup();
        Authors::restored(world, logs)
    }
}

/// Whether `value` holds a texture without a name.
fn unnamed(world: &World, value: &Value) -> bool {
    match value {
        Value::Texture(texture) => world.assets().name(*texture).is_none(),
        Value::Option(Some(value)) => unnamed(world, value),
        Value::List(values) => values.iter().any(|value| unnamed(world, value)),
        Value::Struct(fields) | Value::Variant(_, fields) => {
            fields.iter().any(|(_, value)| unnamed(world, value))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Quat;

    use super::*;
    use crate::assets::Asset;
    use crate::dirs::tests::Scratch;
    use crate::ecs::Operation;
    use crate::edits::{Done, Edit};
    use crate::layer::{KeptScene, Offered, Stack};
    use crate::model::tests::{added, imported};
    use crate::reflect::Reflect;
    use crate::scene_files::SceneFile;
    use crate::snapshot::{Of, Playback, write_paused};
    use crate::{Entity, MeshDraw, ModelNode, Name, PrefabRoot, Transform};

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

    /// A project's context as each of its runs makes it, with two models and a prefab.
    fn run(seed: u64) -> Context {
        let mut cx = Context::seeded(seed);
        cx.project.start = Some("start.ron".into());
        added(&mut cx, "m", imported());
        let mut one = imported();
        one.parts.truncate(1);
        added(&mut cx, "n", one);
        cx.world_mut().register::<PointsAt>().expect("PointsAt");
        let text = Some(lamp("bulb").into());
        cx.add_assets(|assets| assets.add_prefab("lamp".into(), "lamp".into(), text));
        cx
    }

    /// A prefab of a root and `bulb` under it.
    fn lamp(bulb: &str) -> String {
        format!(
            r#"(entities: {{
            "00000000000000a1": (Name: ("lamp"), PointsAt: (target: "00000000000000b2")),
            "00000000000000b2": (Name: ("{bulb}"), Parent: ("00000000000000a1")),
        }})"#
        )
    }

    fn apply(operation: Operation) -> Edit {
        Edit::Apply {
            author: "a".into(),
            operations: vec![operation],
        }
    }

    fn draws(cx: &Context) -> Vec<(Entity, MeshDraw)> {
        let draws = cx.world().query::<(Entity, &MeshDraw)>();
        let mut draws: Vec<_> = draws.map(|(entity, &draw)| (entity, draw)).collect();
        draws.sort_unstable_by_key(|&(entity, _)| entity);
        draws
    }

    /// Restarted before every step, a run undoes and redoes what one that never restarts does.
    /// What was taken out comes back under its handles and IDs, and is named again.
    #[test]
    fn a_restart_before_every_step_loses_nothing_edits_took_out() {
        let mut stack = Stack::default();
        let mut cx = run(1);
        let model = cx.world().assets().model("m").expect("m");
        let other = cx.world().assets().model("n").expect("n");
        let lamp = cx.world().assets().prefab("lamp").expect("lamp");
        let world = cx.world_mut();
        let named = |name: &str| (Transform::IDENTITY, Name(name.into()));
        let top = world.spawn(named("top"));
        let kids = ["first", "second", "third"].map(|name| world.spawn(named(name)));
        let under = world.spawn(PointsAt { target: kids[1] });
        for kid in kids {
            world.set_parent(kid, Some(top)).expect("under it");
        }
        world.set_parent(under, Some(kids[1])).expect("under it");
        let outside = [1, 2].map(|kid| world.spawn(PointsAt { target: kids[kid] }));
        let back = PointsAt { target: outside[0] };
        world.insert(kids[1], back).expect("alive");
        let root = model.spawn(world, Transform::IDENTITY);
        let copies = [0; 3].map(|_| model.spawn(world, Transform::IDENTITY));
        let lamps = [0; 6].map(|_| {
            let lamp = lamp.spawn(world, Transform::IDENTITY);
            lamp.expect("spawned")
        });
        // Code has changed the last three's entities.
        let bulbs = [3, 4, 5].map(|at| world.get::<PointsAt>(lamps[at]).expect("one").target);
        for bulb in [bulbs[0], bulbs[2]] {
            world.set_parent(bulb, None).expect("no cycle");
        }
        world.remove::<Name>(lamps[3]).expect("alive");
        world.despawn(bulbs[1]).expect("alive");
        // One loses its prefab, and what the scene has under its bulb stays.
        let shade = world.spawn(named("shade"));
        let bulb = world.get::<PointsAt>(lamps[1]).expect("one").target;
        world.set_parent(shade, Some(bulb)).expect("under it");
        // And what code attached to the nodes of one that takes another model.
        for (_, node) in world.nodes_of(root) {
            let held = world.spawn(named("held"));
            world.set_parent(held, Some(node)).expect("under it");
        }
        let draw = MeshDraw::from_parts(0, 0, true, false, &[7]).expect("a draw");
        let drawn = world.spawn((Transform::IDENTITY, draw));
        stack.attach(&mut cx).expect("attached");
        let id = |entity| cx.world().id(entity).expect("alive");
        let remove = |entity, component: &str| Operation::Remove {
            entity: id(entity),
            component: component.to_owned().into(),
        };
        let delete = |entity| Operation::Delete { entity: id(entity) };
        let set = |entity, component: &str, path: &str, value| Operation::Set {
            entity: id(entity),
            component: component.to_owned().into(),
            path: path.into(),
            value,
        };
        let edits = [
            Operation::Create {
                entity: None,
                parent: Some(id(top)),
                components: vec![("Name".into(), Name("made".into()).to_value())],
            },
            set(kids[1], "Name", "0", Value::String("renamed".into())),
            delete(under),
            delete(kids[2]),
            // Its undo names an entity that's out.
            set(outside[1], "PointsAt", "target", Value::Entity(outside[0])),
            remove(kids[0], "Name"),
            remove(drawn, "MeshDraw"),
            delete(kids[1]),
            set(root, "ModelRoot", "0", Value::Model(other)),
            remove(copies[0], "ModelRoot"),
            delete(copies[1]),
            Operation::Unlink {
                entity: id(lamps[0]),
            },
            remove(lamps[1], "PrefabRoot"),
            delete(lamps[2]),
            Operation::Add {
                entity: id(bulbs[0]),
                component: "PrefabRoot".into(),
                value: PrefabRoot(lamp).to_value(),
            },
            Operation::Unlink {
                entity: id(lamps[3]),
            },
            Operation::Unlink {
                entity: id(lamps[4]),
            },
            Operation::Reparent {
                entity: id(bulbs[2]),
                parent: Some(id(lamps[5])),
            },
            delete(top),
            delete(outside[0]),
        ];
        // A gesture turns by two angles.
        let turns = ["rotation.x", "rotation.y"].map(|angle| Edit::Amend {
            author: "a".into(),
            gesture: 1,
            operations: vec![set(drawn, "Transform", angle, Value::F32(2.0))],
        });
        let steps = edits.len() + 1;
        for edit in edits.map(apply).into_iter().chain(turns) {
            let said = format!("{edit:?}");
            offer(&mut stack, &mut cx, edit, false).expect(&said);
        }
        assert_eq!(cx.scene.scenes.open.made.len(), 1);
        let mut again = Stack::default();
        let mut restarted = run(2);
        let saved = snapshot(&cx);
        (again.restore(&mut restarted, &saved, true)).expect("restored");
        for step in 0..2 * steps {
            let edit = |author: &str| match step < steps {
                true => undo(author),
                false => Edit::Redo {
                    author: author.into(),
                    force: false,
                },
            };
            let done = offer(&mut stack, &mut cx, edit("a"), false).expect("stepped");
            let what = format!("step {step}: {done:?}");
            let now = offer(&mut again, &mut restarted, edit("a"), false).expect(&what);
            assert_eq!(now, done, "step {step}");
            assert_eq!(restarted.world().hash(), cx.world().hash(), "{what}");
            assert_eq!(draws(&restarted), draws(&cx), "{what}");
            let made = |cx: &Context| cx.scene.scenes.open.made.clone();
            assert_eq!(made(&restarted), made(&cx), "{what}");
            let saved = snapshot(&restarted);
            again = Stack::default();
            (again.restore(&mut restarted, &saved, true)).expect(&what);
            assert_eq!(restarted.world().hash(), cx.world().hash(), "{what}");
        }
    }

    /// An instance out of the world as its prefab's file changes takes the changes once an undo or
    /// redo puts it back, after restarts too, and where a prefab in it changed.
    #[test]
    fn an_instance_put_back_after_a_restart_takes_its_prefabs_files_changes() {
        let more = |bulb: &str| {
            let more = r#""00000000000000c3": (Name: ("more"), Parent: ("00000000000000a1"))})"#;
            lamp(bulb).replace("})", more)
        };
        // The lamp's file, as each run starts and as it is saved in that run.
        let texts = [
            [lamp("bulb"), more("saved")],
            [more("saved"), lamp("saved again")],
            // This one was saved while no run was up.
            [more("the last"), more("the last")],
        ];
        let run = |seed: u64, lamp: &str| {
            let mut cx = run(seed);
            let post = r#"(entities: {
                "00000000000000d4": (Name: ("post")),
                "00000000000000e5": (Parent: ("00000000000000d4"), PrefabRoot: ("lamp")),
            })"#;
            cx.add_assets(|assets| {
                assets.set_prefab_text(assets.prefab("lamp").expect("lamp"), lamp.into());
                assets.add_prefab("post".into(), "post".into(), Some(post.into()));
            });
            cx
        };
        let save = |cx: &mut Context, text: &str| {
            let lamp = cx.world().assets().prefab("lamp").expect("lamp");
            cx.reload_prefab(lamp, "lamp".as_ref(), text.to_owned(), false);
        };
        let mut ends = Vec::new();
        for restarts in [false, true] {
            let mut stack = Stack::default();
            let mut cx = run(1, &texts[0][0]);
            let prefabs = ["lamp", "post"].map(|name| {
                let prefab = cx.world().assets().prefab(name);
                prefab.expect("a prefab")
            });
            let world = cx.world_mut();
            let plain = world.spawn(Transform::IDENTITY);
            let instances = prefabs.map(|prefab| {
                [0; 2].map(|_| {
                    let root = prefab.spawn(world, Transform::IDENTITY).expect("spawned");
                    world.id(root).expect("alive")
                })
            });
            let plain = world.id(plain).expect("alive");
            stack.attach(&mut cx).expect("attached");
            let mut steps = 0;
            let mut edit = |cx: &mut Context, operation: Operation| {
                let said = operation.to_string();
                offer(&mut stack, cx, apply(operation), false).expect(&said);
                steps += 1;
            };
            for [deleted, unlinked] in instances {
                edit(&mut cx, Operation::Delete { entity: deleted });
                let remove = Operation::Remove {
                    entity: unlinked,
                    component: "PrefabRoot".into(),
                };
                edit(&mut cx, remove);
            }
            // Two whose undo takes them out.
            for prefab in prefabs {
                let link = vec![("PrefabRoot".into(), PrefabRoot(prefab).to_value())];
                let create = Operation::Create {
                    entity: None,
                    parent: Some(plain),
                    components: link,
                };
                edit(&mut cx, create);
            }
            for _ in 0..2 {
                offer(&mut stack, &mut cx, undo("a"), false).expect("undone");
            }
            save(&mut cx, &texts[0][1]);
            for (seed, [start, text]) in (2..).zip(&texts[1..]) {
                if restarts {
                    let saved = snapshot(&cx);
                    (stack, cx) = (Stack::default(), run(seed, start));
                    stack.restore(&mut cx, &saved, true).expect("restored");
                } else {
                    save(&mut cx, start);
                }
                save(&mut cx, text);
            }
            let mut hashes = Vec::new();
            for step in 0..2 + steps {
                let edit = match step < 2 {
                    true => Edit::Redo {
                        author: "a".into(),
                        force: false,
                    },
                    false => undo("a"),
                };
                let done = offer(&mut stack, &mut cx, edit, false).expect("stepped");
                hashes.push((format!("{done:?}"), cx.world().hash().content));
                let bulbs = cx.world().query::<&Name>();
                let old = bulbs.filter(|Name(name)| name.contains("saved") || name == "bulb");
                assert_eq!(old.count(), 0, "step {step}, restarts: {restarts}");
            }
            ends.push(hashes);
        }
        assert_eq!(ends[0], ends[1]);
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
        #[reflect(default = 3)]
        added: i32,
    }

    #[derive(Clone, crate::Component)]
    struct Removed {
        value: i32,
    }

    /// Entities a deletion took, and whole components set, come back as the world does where types
    /// and assets changed, and the undo says how they differ. An edit of a component that
    /// the game no longer has, or that no restart can keep, is refused whole, and leaves the edits
    /// before it to undo.
    #[test]
    fn an_undo_after_a_code_edit_says_what_it_could_not_give_back() {
        let dir = Scratch::new("history-code-edit");
        std::fs::create_dir_all(&dir.0).expect("a directory");
        let path = dir.0.join("lamp.prefab");
        let run = |seed, meshes: &[&str], bulb| {
            std::fs::write(&path, lamp(bulb)).expect("written");
            let mut cx = Context::seeded(seed).root(&dir.0);
            for name in meshes {
                let mesh = cx.add_mesh(name, &[[0.0f32; 3]; 3], &[0, 1, 2]);
                mesh.expect("a mesh");
            }
            cx.load_named([Asset::Model("gg:cube"), Asset::Model("gg:sphere")], false);
            cx.world_mut().register::<PointsAt>().expect("PointsAt");
            let lamp = cx.add_prefab("lamp", "lamp.prefab").expect("a prefab");
            (cx, lamp)
        };
        let mut stack = Stack::default();
        let (mut cx, prefab) = run(1, &["tri"], "bulb");
        let model = cx.world().assets().model("gg:cube").expect("a cube");
        let other = cx.world().assets().model("gg:sphere").expect("a sphere");
        let world = cx.world_mut();
        // No shader of the game's draws it, so the next run can't match it.
        let draw = MeshDraw::from_parts(0, 0, true, false, &[]).expect("a draw");
        let entity = world.spawn((
            Transform::IDENTITY,
            Before { value: 5 },
            Removed { value: 1 },
            draw,
        ));
        let undrawn = world.spawn((Transform::IDENTITY, draw));
        let plain = world.spawn(Transform::IDENTITY);
        let roots = [0; 2].map(|_| model.spawn(world, Transform::IDENTITY));
        let lamps = [0; 2].map(|_| prefab.spawn(world, Transform::IDENTITY).expect("spawned"));
        let id = |entity| world.id(entity).expect("alive");
        let (id, undrawn, roots, lamps) = (id(entity), id(undrawn), roots.map(id), lamps.map(id));
        let plain = world.id(plain).expect("alive");
        let drawn = |cx: &Context| cx.world().query::<(&ModelNode, &MeshDraw)>().count();
        let nodes = drawn(&cx);
        assert_ne!(nodes, 0);
        stack.attach(&mut cx).expect("attached");
        let set = |component: &'static str| Operation::Set {
            entity: id,
            component: component.into(),
            path: "value".into(),
            value: Value::Int(7),
        };
        let link = apply(Operation::Add {
            entity: plain,
            component: "PrefabRoot".into(),
            value: PrefabRoot(prefab).to_value(),
        });
        stack.edit(&mut cx, link).expect("linked");
        stack.edit(&mut cx, set_x("a", id, 1.0)).expect("first");
        let mut mixed = set_x("a", id, 2.0);
        if let Edit::Apply { operations, .. } = &mut mixed {
            operations.push(set("Removed"));
        }
        stack.edit(&mut cx, mixed).expect("mixed");
        let whole = Operation::Set {
            entity: id,
            component: "Data".into(),
            path: String::new(),
            value: Before { value: 6 }.to_value(),
        };
        stack.edit(&mut cx, apply(whole)).expect("whole");
        stack.edit(&mut cx, apply(set("Data"))).expect("data");
        let remove = apply(Operation::Remove {
            entity: undrawn,
            component: "MeshDraw".into(),
        });
        stack.edit(&mut cx, remove).expect("removed");
        for entity in [id, roots[0], lamps[0]] {
            let delete = apply(Operation::Delete { entity });
            stack.edit(&mut cx, delete).expect("deleted");
        }
        cx.reload_prefab(prefab, &path, lamp("saved"), false);
        let delete = apply(Operation::Delete { entity: lamps[1] });
        stack.edit(&mut cx, delete).expect("deleted");
        let swap = apply(Operation::Set {
            entity: roots[1],
            component: "ModelRoot".into(),
            path: "0".into(),
            value: Value::Model(other),
        });
        stack.edit(&mut cx, swap).expect("another model");
        let saved = snapshot(&cx);

        let mut stack = Stack::default();
        let (mut cx, prefab) = run(2, &["first", "tri"], "saved");
        cx.world_mut().register::<After>().expect("Data");
        stack.restore(&mut cx, &saved, true).expect("restored");
        let more = r#""00000000000000c3": (Parent: ("00000000000000a1"))})"#;
        let more = lamp("saved again").replace("})", more);
        cx.reload_prefab(prefab, &path, more, false);
        // What this run lacks doesn't keep the next restart from saving it.
        snapshot(&cx);
        let step = |stack: &mut Stack, cx: &mut Context| match stack.edit(cx, undo("a")) {
            Ok(Done::Stepped(Some(step))) => Ok(step.changed.join("; ")),
            Ok(done) => panic!("{done:?}"),
            Err(error) => Err(error),
        };
        // A model's nodes take its draws as they are now.
        assert_eq!(step(&mut stack, &mut cx).expect("the model"), "");
        assert_eq!(drawn(&cx), nodes / 2);
        // An instance takes what its prefab's file says now, whenever that changed.
        let bulb = |cx: &Context, lamp| {
            let lamp = cx.world().entity(lamp).expect("back");
            let bulb = cx.world().get::<PointsAt>(lamp).expect("PointsAt").target;
            cx.world().get::<Name>(bulb).expect("a bulb").0.clone()
        };
        for lamp in [lamps[1], lamps[0]] {
            assert_eq!(step(&mut stack, &mut cx).expect("a lamp"), "");
            assert_eq!(bulb(&cx, lamp), "saved again");
        }
        assert_eq!(step(&mut stack, &mut cx).expect("the root"), "");
        assert_eq!(drawn(&cx), nodes);
        let changed = step(&mut stack, &mut cx).expect("the deletion");
        for left in ["`Removed`: left out", "`MeshDraw`: "] {
            assert!(changed.contains(left), "{changed}");
        }
        let entity = cx.world().entity(id).expect("back");
        let data = |cx: &Context| {
            let &After { value, added } = cx.world().get(entity).expect("Data");
            (value, added)
        };
        assert_eq!(data(&cx), (7, 3));
        let refused = step(&mut stack, &mut cx).expect_err("the draw");
        assert_eq!(refused.code(), "ops.lost");
        assert!(refused.to_string().contains("`MeshDraw`: "), "{refused}");
        assert_eq!(step(&mut stack, &mut cx).expect("data"), "");
        assert_eq!(data(&cx), (6, 3));
        let changed = step(&mut stack, &mut cx).expect("the whole of it");
        assert!(changed.contains("`Data.added`: added"), "{changed}");
        assert_eq!(data(&cx), (5, 3));
        let refused = step(&mut stack, &mut cx).expect_err("Removed");
        assert_eq!(refused.code(), "reflect.unknown_type");
        assert!(refused.to_string().contains("`Removed"), "{refused}");
        assert_eq!(x(&cx, id), 2.0);
        assert_eq!(step(&mut stack, &mut cx).expect("the first"), "");
        assert_eq!(x(&cx, id), 0.0);
        // The link's takes out what the prefab's file gave its instance since, in this run too.
        let under = |cx: &Context| {
            let plain = cx.world().entity(plain).expect("alive");
            cx.world().children(plain).expect("alive").count()
        };
        assert_eq!(under(&cx), 2);
        assert_eq!(step(&mut stack, &mut cx).expect("the link"), "");
        assert_eq!(under(&cx), 0);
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
        let mut open = Open::default();
        let history =
            SavedWorld::capture(&world, &authors, &open, MOST_BYTES, false).expect("history");

        let mut loaded = World::seeded(3);
        let filler = loaded.spawn(Transform::IDENTITY);
        loaded.despawn(filler).expect("free slot");
        let now = loaded.spawn(Transform::IDENTITY);
        let holder = loaded.spawn(PointsAt {
            target: Entity::DEAD,
        });
        assert_eq!(world.id(target), loaded.id(now));
        assert_ne!(target, now);
        let mut authors = history.restore(&mut loaded, Opaque::Keep, &mut open, "test");
        authors.edit(&mut loaded, undo("a")).expect("undone");
        assert_eq!(
            loaded.get::<PointsAt>(holder).expect("reference").target,
            now
        );
    }

    /// Undone after a restart, a turn by one angle leaves what code turned since, as before one.
    #[test]
    fn a_turn_undone_after_a_restart_leaves_what_code_turned_since() {
        let mut world = World::seeded(3);
        let entity = world.spawn(Transform::IDENTITY);
        let mut authors = Authors::default();
        let turn = apply(Operation::Set {
            entity: world.id(entity).expect("alive"),
            component: "Transform".into(),
            path: "rotation.y".into(),
            value: Value::F32(2.0),
        });
        authors.edit(&mut world, turn).expect("turned");
        let spin = Quat::from_rotation_z(0.8);
        let at = world.get_mut::<Transform>(entity).expect("its own");
        at.rotation = spin * at.rotation;
        let mut open = Open::default();
        let saved = SavedWorld::capture(&world, &authors, &open, MOST_BYTES, false);
        let line = serde_json::to_string(&saved.expect("history")).expect("JSON");
        let saved: SavedWorld = serde_json::from_str(&line).expect("its own");
        let mut authors = saved.restore(&mut world, Opaque::Keep, &mut open, "test");
        authors.edit(&mut world, undo("a")).expect("undone");
        let now = world.get::<Transform>(entity).expect("its own").rotation;
        assert!(now.angle_between(spin) < 1e-3, "{now}");
    }

    /// The oldest edits of any author go for room, never the whole history, however many name
    /// what's gone.
    #[test]
    fn a_history_past_its_room_keeps_the_newest_edits() {
        const ROOM: usize = 16 << 10;
        let mut world = World::seeded(3);
        let target = world.spawn(Transform::IDENTITY);
        let moved = world.spawn(Transform::IDENTITY);
        for _ in 0..400 {
            world.spawn(PointsAt { target });
        }
        let mut loaded = world.clone();
        loaded.despawn(target).expect("alive");
        let [target, moved] = [target, moved].map(|entity| world.id(entity).expect("alive"));
        let mut authors = Authors::default();
        for x in 0..50 {
            let set = set_x("a", moved, f64::from(x));
            authors.edit(&mut world, set).expect("set");
        }
        let set = set_x("b", moved, 0.5);
        authors.edit(&mut world, set).expect("set");
        let delete = apply(Operation::Delete { entity: target });
        authors.edit(&mut world, delete).expect("deleted");
        let mut open = Open::default();
        let saved = SavedWorld::capture(&world, &authors, &open, ROOM, false).expect("history");
        let line = serde_json::to_string(&saved).expect("JSON").len();
        assert!(line <= ROOM + ROOM / 16, "{line}");
        let mut authors = saved.restore(&mut loaded, Opaque::Keep, &mut open, "test");
        let kept = authors.entries(&loaded);
        assert!((3..52).contains(&kept), "{kept}");
        authors.edit(&mut loaded, undo("a")).expect("undone");
        assert!(loaded.entity(target).is_some());
        let undone = authors.edit(&mut loaded, undo("b")).expect("undone");
        assert!(matches!(undone, Done::Stepped(Some(_))));

        // The scenes edited in play share a snapshot's room with it alike.
        let scenes = ["a", "b", "c"].map(|name| {
            let mut world = World::seeded(5);
            let named = world.spawn(Name(String::new()));
            let entity = world.id(named).expect("alive");
            let mut authors = Authors::default();
            for letter in 'a'..='l' {
                let name = apply(Operation::Set {
                    entity,
                    component: "Name".into(),
                    path: "0".into(),
                    value: Value::String(format!("{letter}{}", "\"".repeat(40_000))),
                });
                authors.edit(&mut world, name).expect("named");
            }
            let open = Open {
                made: vec![entity],
                ..Open::default()
            };
            let file = SceneFile::new(name.into(), name.to_owned(), "");
            KeptScene::of(world, file).with(open, authors)
        });
        let of = Of {
            world: &loaded,
            scenes: &[],
            cached: &[],
            open: &open,
            scripts: &[],
            mods: &[],
            seen: None,
            took: false,
            sent: false,
            exposure: None,
        };
        let playback = Playback {
            kept: &scenes,
            ..Playback::default()
        };
        let file = write_paused(&of, &Run::Playing, playback, "Tested", &[], 4).expect("written");
        assert!(file.len() < MOST_BYTES, "{}", file.len());
        let file = Snapshot::parse(file, "test".into(), "Tested").expect("read");
        let kept = file.restore_kept(&mut Context::seeded(6));
        let kept = kept.iter().map(|kept| kept.authors.entries(&kept.world));
        let kept: Vec<usize> = kept.collect();
        assert!((3..12).contains(&kept[0]), "{kept:?}");
        assert_eq!(kept, [kept[0]; 3]);
    }

    /// A prefab's text past the history's room costs no undo. The instance it made comes back
    /// without its file's changes, and the undo says so.
    #[test]
    fn a_prefabs_text_past_the_historys_room_costs_no_undo() {
        const ROOM: usize = 16 << 10;
        let mut cx = run(1);
        let prefab = cx.world().assets().prefab("lamp").expect("lamp");
        let long = format!("{}//{}", lamp("bulb"), "x".repeat(ROOM));
        cx.reload_prefab(prefab, "lamp".as_ref(), long, false);
        let world = cx.world_mut();
        let plain = world.spawn(Transform::IDENTITY);
        let plain = world.id(plain).expect("alive");
        let root = prefab.spawn(world, Transform::IDENTITY).expect("spawned");
        let root = world.id(root).expect("alive");
        let mut authors = Authors::default();
        let delete = apply(Operation::Delete { entity: root });
        for edit in [set_x("a", plain, 1.0), set_x("a", plain, 2.0), delete] {
            authors.edit(world, edit).expect("edited");
        }
        cx.reload_prefab(prefab, "lamp".as_ref(), lamp("saved"), false);
        let mut open = Open::default();
        let saved = SavedWorld::capture(cx.world(), &authors, &open, ROOM, false);
        let saved = saved.expect("history");
        let mut loaded = cx.world().clone();
        let mut authors = saved.restore(&mut loaded, Opaque::Keep, &mut open, "test");
        for step in 0..3 {
            let Done::Stepped(Some(stepped)) =
                authors.edit(&mut loaded, undo("a")).expect("undone")
            else {
                panic!("undo {step} is gone");
            };
            let changed = stepped.changed.concat();
            assert_eq!(
                changed.contains("prefab file's changes"),
                step == 0,
                "{changed}"
            );
        }
        assert!(loaded.entity(root).is_some());
    }

    /// An undo after a restart still can't take back what another author set later on an entity
    /// that was deleted as the run restarted.
    #[test]
    fn a_restart_keeps_who_set_what_on_entities_deleted() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let entity = cx.world_mut().spawn(Transform::IDENTITY);
        let id = cx.world().id(entity).expect("alive");
        stack.attach(&mut cx).expect("attached");
        for (author, to) in [("b", 1.0), ("a", 2.0)] {
            offer(&mut stack, &mut cx, set_x(author, id, to), false).expect("set");
        }
        let delete = apply(Operation::Delete { entity: id });
        offer(&mut stack, &mut cx, delete, false).expect("deleted");
        let saved = snapshot(&cx);
        let mut stack = Stack::default();
        let mut cx = Context::seeded(2);
        stack.restore(&mut cx, &saved, true).expect("restored");
        offer(&mut stack, &mut cx, undo("a"), false).expect("back");
        let refused = offer(&mut stack, &mut cx, undo("b"), false).expect_err("over a's");
        assert_eq!(refused.code(), "ops.overwrites");
        assert_eq!(x(&cx, id), 2.0);
    }

    /// As a copy plays, an undo of what the restart lost drops it from the world as edited's log
    /// too. So that world takes the undos of the edits before it.
    #[test]
    fn an_edit_a_restart_lost_goes_from_both_worlds_logs() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let entity = (cx.world_mut()).spawn((Transform::IDENTITY, Removed { value: 1 }));
        let id = cx.world().id(entity).expect("alive");
        stack.attach(&mut cx).expect("attached");
        offer(&mut stack, &mut cx, set_x("a", id, 1.0), false).expect("set");
        let remove = apply(Operation::Remove {
            entity: id,
            component: "Removed".into(),
        });
        offer(&mut stack, &mut cx, remove, false).expect("removed");
        stack.play(&mut cx, 0);
        let saved = snapshot(&cx);
        let mut stack = Stack::default();
        let mut cx = Context::seeded(2);
        stack.restore(&mut cx, &saved, true).expect("restored");
        let refused = offer(&mut stack, &mut cx, undo("a"), false).expect_err("no such type");
        assert_eq!(refused.code(), "ops.lost");
        assert!(stack.take_not_kept().is_none());
        offer(&mut stack, &mut cx, undo("a"), false).expect("undone");
        assert!(stack.take_not_kept().is_none());
        stack.stop(&mut cx);
        assert_eq!(x(&cx, id), 0.0);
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
            [("a".into(), 0), ("a".into(), 1), ("a".into(), 2)]
        );
        for _ in 0..3 {
            offer(&mut stack, &mut cx, undo("a"), false).expect("undone");
        }
        assert!(cx.world().entity(ids[0]).is_none());
        assert!(stack.take_not_kept().is_none(), "the copy's alone");
        for i in 0..1_001 {
            offer(&mut stack, &mut cx, set_x("a", id, f64::from(i)), i == 0).expect("set");
        }
        assert!(cx.dev.edited.as_ref().expect("held").played.is_empty());
    }
}
