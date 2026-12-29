//! Authors' edits that pass through a playing copy to the world that keeps them ([`Stack::play`]).
//!
//! It's the world as edited, or, once the copy's ticks have changed scene, the new scene's own
//! ([`KeptScene`](super::KeptScene)).
//!
//! Because they pass, `stop` keeps them and a scene save writes them, while what the copy's ticks
//! did is dropped. An edit of only the copy (the API's `play`) passes nothing. Undoing or redoing
//! such an edit passes nothing either.

use std::cmp::Ordering;
use std::mem;

use gg_core::{Error, Result};
use tracing::warn;

use super::Context;
use super::Keeper;
#[cfg(doc)]
use super::Stack;
#[cfg(doc)]
use crate::TileMap;
use crate::codes;
use crate::ecs::{Log, Operation};
#[cfg(doc)]
use crate::edits::Authors;
#[cfg(doc)]
use crate::edits::rows::redrawn;
use crate::edits::rows::{make_maps, maps_of, redraw, same_field, sets_rows};
use crate::edits::{Done, Edit};
use crate::reflect::Value;
use crate::scene_files;

/// An author's edit of a playing copy, as the copy's log was before it took it.
pub(crate) struct Through {
    edit: Edit,
    /// The operations of the edit the author's log in the copy would step, for an undo or redo.
    ///
    /// For an append, they are the operations of the log's last edit, the edit the append adds to.
    next: Option<Vec<Operation>>,
    /// How many edits the author's log in the copy had done, counted from the first it ever did
    /// ([`Log::first`]).
    ///
    /// It is the log's place for the edit an apply logs or a redo steps. It is one past the place
    /// of the edit an undo steps.
    done: usize,
    /// Total entries (`done + undone`) the author's log in the copy held before the edit, counted
    /// from [`Log::first`].
    held: usize,
    /// Whether the edit changes only the copy.
    play: bool,
    /// For an amend, the tile map's rows that each of its operations changes, if it sets a map's:
    /// as its gesture last gave them ([`Authors::drawn`]), or else as the copy held them.
    rows: Vec<Option<Value>>,
}

/// What became of an edit of a playing copy past the copy.
#[derive(Default)]
pub(crate) struct Passed {
    /// Whether a world that keeps edits took it.
    pub(super) kept: bool,
    /// The refusal, `play.not_kept`, of what the copy took and no world keeps.
    pub(super) not_kept: Option<Error>,
}

impl Through {
    /// Notes the copy's log before it takes `edit`.
    ///
    /// Returns `None` while no copy plays, and for an edit no author makes. `play` marks an edit of
    /// only the copy.
    pub(crate) fn before(cx: &Context, edit: &mut Edit, play: bool) -> Option<Self> {
        cx.dev.edited.as_ref()?;
        if matches!(edit, Edit::Script { .. } | Edit::Scene { .. } | Edit::Renew) {
            return None;
        }
        // The copy and the edited world can assign the same slot to different entities.
        // Bind before either world changes, including for an amend that joins an older entry.
        if !play
            && let Edit::Apply { operations, .. }
            | Edit::Append { operations, .. }
            | Edit::Amend { operations, .. } = edit
        {
            for operation in operations {
                operation.identify(cx.world());
            }
        }
        let author = edit.author();
        let (done, held) = log_of(cx, author).map_or((0, 0), |log| {
            let done = log.first() + log.edits().len();
            (done, done + log.undone().len())
        });
        let log = log_of(cx, author);
        let rows = match &*edit {
            Edit::Amend {
                gesture,
                operations,
                ..
            } if !play => (operations.iter())
                .map(|operation| rows_before(cx, author, *gesture, operation))
                .collect(),
            _ => Vec::new(),
        };
        let next = match edit {
            Edit::Undo { .. } | Edit::Append { .. } => log.and_then(Log::undoable),
            Edit::Redo { .. } => log.and_then(Log::redoable),
            Edit::Apply { .. } | Edit::Amend { .. } => None,
            Edit::Script { .. } | Edit::Scene { .. } | Edit::Renew => return None,
        };
        Some(Self {
            edit: edit.clone(),
            next: next.map(<[Operation]>::to_vec),
            done,
            held,
            play,
            rows,
        })
    }

    /// Keeps `edit` out of an entry of only one side, where it switches between the copy alone and
    /// both worlds: an amend starts an entry of its own, and an append becomes an apply.
    ///
    /// It isn't for a lockstep host, whose joiner's log would go on with the one entry. There the
    /// gesture's number parts the two ([`Lockstep::keep_to_copy`]).
    ///
    /// [`Lockstep::keep_to_copy`]: crate::net::Lockstep::keep_to_copy
    pub(crate) fn split(cx: &mut Context, edit: &mut Edit, play: bool) {
        let Some(edited) = &cx.dev.edited else {
            return;
        };
        let author = edit.author();
        let log = log_of(cx, author);
        let done = log.map_or(0, |log| log.first() + log.edits().len());
        let Some(top) = done.checked_sub(1) else {
            return;
        };
        let mut played = edited.played.iter();
        if played.any(|(by, on)| by == author && *on == top) == play {
            return;
        }
        match edit {
            Edit::Amend { author, .. } => {
                cx.scene.authors.split(author);
                cx.seal_kept(author);
            }
            Edit::Append { author, operations } => {
                *edit = Edit::Apply {
                    author: mem::take(author),
                    operations: mem::take(operations),
                };
            }
            _ => {}
        }
    }

    /// Like [`pass`](Self::pass), and says whether a world keeps the edit.
    pub(crate) fn passed(self, cx: &mut Context, done: &Result<Done>) -> Passed {
        let before = cx.dev.counts.authored;
        let not_kept = self.pass(cx, done);
        let kept = cx.dev.counts.authored != before;
        Passed { kept, not_kept }
    }

    /// Passes the edit through to the world that keeps it ([`Context::keeper`]), in the way `done`
    /// says the copy took it.
    ///
    /// It warns `play.not_kept` where that world refuses the edit. What passes:
    ///
    /// - An apply, append or amend the copy took passes as the copy's log applied it, with the IDs
    ///   its creates and duplicates drew.
    /// - An amend of a tile map's rows, such as a stroke of the editor's Paint, passes only the
    ///   tiles it changed ([`redrawn`]). Its author drew on the copy's rows, which the copy's ticks
    ///   may have changed too, as [`carve`](TileMap::carve) does.
    /// - An append the copy refused dropped the edit it added to. The append passes as an undo of
    ///   that edit.
    /// - An undo or redo passes only if the copy stepped it and that world would step the same
    ///   edit. The two logs step alike only as far as edits passed alike. The copy's log starts as
    ///   a copy of the world as edited's at `play`, and that world may refuse what the copy took.
    ///   An edit that both refuse goes from both logs. One that only the copy's log drops stays in
    ///   the other, where it may undo or redo later. The author's edits before it then step only in
    ///   the copy.
    ///
    /// Nothing passes for an edit of only the copy, or for an undo or redo of one. The copy's log
    /// has such an edit at the place `Edited::played` keeps.
    ///
    /// Returns the refusal it warned of, `play.not_kept`, for an edit the copy took and no world
    /// keeps.
    fn pass(self, cx: &mut Context, done: &Result<Done>) -> Option<Error> {
        let took = done.is_ok();
        let undo = matches!(self.edit, Edit::Undo { .. });
        let author = self.edit.author();
        let (first, now, held) = log_of(cx, author).map_or((0, 0, 0), |log| {
            let now = log.first() + log.edits().len();
            (log.first(), now, now + log.undone().len())
        });
        // Any edit except an amend ends its author's gesture in the copy, refused or not
        // (`Authors::edit`). So the gesture ends in the worlds that keep edits too, passed or not.
        // It also ends there with an amend that the copy's log took as a new entry, as it does in
        // a gesture that its scene changed under.
        if !matches!(self.edit, Edit::Amend { .. }) || now > self.done {
            cx.seal_kept(author);
        }
        let edited = cx.dev.edited.as_mut().expect("a copy plays");
        // An entry keeps its place in its log as it's undone and redone. A new entry takes the
        // place of the undone entries and drops them. A refused step or append may drop an entry,
        // shifting every later undone entry down by one.
        let played = &mut edited.played;
        let stepped = match self.edit {
            Edit::Undo { .. } => self.done.checked_sub(1),
            Edit::Redo { .. } => Some(self.done),
            _ => {
                if now > self.done {
                    played.retain(|(by, at)| by != author || *at < self.done);
                    if self.play {
                        played.push((author.to_owned(), self.done));
                    }
                }
                None
            }
        };
        let alone =
            stepped.is_some_and(|at| played.iter().any(|(by, on)| by == author && *on == at));
        let dropped = if !took {
            match self.edit {
                Edit::Undo { .. } | Edit::Append { .. } if now < self.done => {
                    self.done.checked_sub(1)
                }
                Edit::Redo { .. } if held < self.held => Some(self.done),
                _ => None,
            }
        } else {
            None
        };
        if let Some(dropped) = dropped {
            played.retain_mut(|(by, at)| {
                if by != author {
                    return true;
                }
                match (*at).cmp(&dropped) {
                    Ordering::Less => true,
                    Ordering::Equal => false,
                    Ordering::Greater => {
                        *at -= 1;
                        true
                    }
                }
            });
        }
        // Entries below first have been evicted and can never be stepped again.
        played.retain(|(by, at)| by != author || (first..held).contains(at));
        if self.play || alone {
            return None;
        }
        let keeper = match cx.keeper_made() {
            Some(keeper) => keeper,
            None if !matches!(done, Ok(Done::Applied(_) | Done::Stepped(Some(_)))) => return None,
            None => match cx.keeper() {
                Ok(keeper) => keeper,
                Err(error) => {
                    let author = self.edit.author();
                    let message = format!(
                        "only the playing copy took an edit of {author}'s, which a stop drops and \
                         a scene save leaves out: {error:#}"
                    );
                    warn!(code = codes::PLAY_NOT_KEPT.as_str(), author, "{message}");
                    return Some(Error::new(codes::PLAY_NOT_KEPT, message));
                }
            },
        };
        let edit = match self.edit {
            Edit::Apply { author, operations } if took && !operations.is_empty() => {
                let operations = last(cx, &author);
                Edit::Apply { author, operations }
            }
            Edit::Append { author, .. } if took => {
                let operations = last(cx, &author);
                match self.next {
                    // Its last edit grew by what it added.
                    Some(before) => {
                        let operations = operations[before.len().min(operations.len())..].to_vec();
                        Edit::Append { author, operations }
                    }
                    // With no edit to add to, it applied as an edit of its own.
                    None => Edit::Apply { author, operations },
                }
            }
            // A refused append rolled back and dropped the edit it added to. The exception is a
            // roll back that was refused too, so the copy's log kept the edit.
            Edit::Append { author, .. } => {
                let base = self.next?;
                let kept = log_of(cx, &author).and_then(Log::undoable) == Some(&base[..]);
                if kept || !steps(cx, keeper, &author, true, &base) {
                    return None;
                }
                // Forced, because the copy rolled it back over any later set.
                Edit::Undo {
                    author,
                    force: true,
                }
            }
            Edit::Amend {
                author,
                gesture,
                mut operations,
            } if took => {
                // The copy's frames and ticks made its generated maps. That world has neither, and
                // a tile drawn on a map it hasn't made would stand for the whole.
                if self.rows.iter().any(Option::is_some) {
                    let maps = maps_of(cx.kept_world(keeper), &operations);
                    cx.make_kept_maps(keeper, &maps);
                }
                for (operation, rows) in operations.iter_mut().zip(self.rows) {
                    if let Some(from) = rows {
                        redraw(operation, &from, cx.kept_world(keeper));
                    }
                }
                Edit::Amend {
                    author,
                    gesture,
                    operations,
                }
            }
            Edit::Undo { author, force } | Edit::Redo { author, force } => {
                // Even a dropped step can succeed in the held world. Such a refusal must leave
                // the scene a save writes untouched, including its own undo history.
                if !matches!(done, Ok(Done::Stepped(Some(_)))) {
                    if dropped.is_some() && steps(cx, keeper, &author, undo, &self.next?) {
                        drop_refused(cx, keeper, author, undo, force);
                    }
                    return None;
                }
                if !steps(cx, keeper, &author, undo, &self.next?) {
                    let step = if undo { "undo" } else { "redo" };
                    let message = format!(
                        "the playing copy's {step} doesn't pass through to the scene as edited, \
                         which would step another edit of {author}'s: a stop leaves that scene as \
                         it is, and a scene save writes it so"
                    );
                    warn!(code = codes::PLAY_NOT_KEPT.as_str(), author, "{message}");
                    return Some(Error::new(codes::PLAY_NOT_KEPT, message));
                }
                if undo {
                    Edit::Undo { author, force }
                } else {
                    Edit::Redo { author, force }
                }
            }
            _ => return None,
        };
        // The copies' IDs go by the order of what's copied, which a change of scene or a restart
        // leaves otherwise in one of the two worlds.
        if let Edit::Apply { operations, .. }
        | Edit::Append { operations, .. }
        | Edit::Amend { operations, .. } = &edit
        {
            let world = match keeper {
                Keeper::Edited => &mut cx.dev.edited.as_mut().expect("a copy plays").world,
                Keeper::Kept(at) => &mut cx.dev.kept[at].world,
            };
            for operation in operations {
                if let Operation::Duplicate { entity, .. } = operation {
                    world.order_children_like(&cx.world, *entity);
                }
            }
        }
        let makes = matches!(
            &edit,
            Edit::Apply { operations, .. }
            | Edit::Append { operations, .. }
            | Edit::Amend { operations, .. }
                if operations.iter().any(|operation| matches!(
                    operation,
                    Operation::Create { .. } | Operation::Duplicate { .. }
                ))
        );
        let author = edit.author().to_owned();
        let applied = |cx: &mut Context, edit| cx.keep_edit(edit);
        let refused = cx.in_keeper(keeper, |cx| {
            let before = cx.world().author_steps();
            let done = scene_files::edit_open(cx, edit, applied);
            if cx.world().author_steps() != before {
                cx.dev.counts.authored += 1;
            }
            done.err()
        });
        // A save may write what the edit made to a cell's file. Once that cell is out, only the
        // stream keeps the world as edited from drawing the same ID after a stop.
        if makes && refused.is_none() {
            let edited = cx.dev.edited.as_mut().expect("a copy plays");
            edited.world.draw_ids_after(&cx.world);
        }
        let error = refused?;
        // Entities code spawned as the copy played, such as a round's, belong only to the copy.
        // So do the cells' that came in only as it played: a kept scene never ticks, and the open
        // one brings no cell in then.
        let why = match keeper {
            _ if error.code() != gg_world::codes::ECS_NO_ENTITY => "",
            Keeper::Edited => {
                ", as the entity is the playing copy's alone, such as one its code spawned or a \
                 cell that came in as it played holds: stop and play again to edit that cell"
            }
            Keeper::Kept(_) => {
                ", as the entity is the playing copy's alone, such as one its code spawned or a \
                 cell's file holds: open the scene to edit its cells"
            }
        };
        let message = format!(
            "the playing copy took an edit of {author}'s that the scene as edited refuses{why}: a \
             stop leaves that scene without it, and a scene save leaves it out. {error:#}"
        );
        warn!(
            code = codes::PLAY_NOT_KEPT.as_str(),
            author,
            refused = error.code().as_str(),
            "{message}"
        );
        Some(Error::new(codes::PLAY_NOT_KEPT, message))
    }
}

/// The rows that `operation`, in `author`'s gesture `gesture`, changes in the copy in `cx`'s place
/// ([`Through::rows`]), or `None` if it sets no map's.
fn rows_before(cx: &Context, author: &str, gesture: u64, operation: &Operation) -> Option<Value> {
    let world = cx.world();
    let Operation::Set {
        entity,
        component,
        path,
        ..
    } = operation
    else {
        return None;
    };
    if !sets_rows(world, operation) {
        return None;
    }
    let drawn = cx.scene.authors.drawn(world, author, gesture, operation);
    drawn.cloned().or_else(|| {
        let had = world.get_field(world.entity(*entity)?, component, path);
        had.ok()
    })
}

/// `author`'s log of the world in `cx`'s place.
fn log_of<'a>(cx: &'a Context, author: &str) -> Option<&'a Log> {
    let mut logs = cx.scene.authors.logs(cx.world());
    logs.find(|(name, _)| *name == author).map(|(_, log)| log)
}

/// Whether `author`'s log in `keeper`'s world would undo, or else redo, an edit of `operations`.
///
/// Sets of one tile map's rows are one edit whatever they set, because each world has its own rows
/// ([`Through::pass`]).
fn steps(cx: &Context, keeper: Keeper, author: &str, undo: bool, operations: &[Operation]) -> bool {
    let world = cx.kept_world(keeper);
    let mut logs = cx.kept_authors(keeper).logs(world);
    let log = logs.find(|(name, _)| *name == author).map(|(_, log)| log);
    let ours = log.and_then(if undo { Log::undoable } else { Log::redoable });
    ours.is_some_and(|ours| {
        let alike = |(ours, theirs): (&Operation, &Operation)| {
            // A NaN isn't equal to itself, but both logs write it alike.
            let same = || sets_rows(world, ours) || format!("{ours:?}") == format!("{theirs:?}");
            ours == theirs || (same_field(ours, theirs) && same())
        };
        ours.len() == operations.len() && ours.iter().zip(operations).all(alike)
    })
}

/// Drops the edit that `author`'s undo, or else redo, would step from the log of `keeper`'s world
/// too, if that world also refuses it, such as for a type the game no longer has. So the two logs
/// go on stepping alike.
///
/// The edit stays where that world would take it, or keeps it as it refuses it, such as until
/// another author's undo brings back the entity it needs (`ops.entity_out`).
fn drop_refused(cx: &mut Context, keeper: Keeper, author: String, undo: bool, force: bool) {
    let step = if undo {
        Edit::Undo { author, force }
    } else {
        Edit::Redo { author, force }
    };
    cx.in_keeper(keeper, |cx| {
        let mut world = cx.world().clone();
        let (from, to) = (cx.world().serial(), world.serial());
        let mut authors = cx.scene.authors.copied(from, to);
        let maps = authors.maps_of(&world, &step);
        make_maps(&mut world, &maps);
        if authors.edit(&mut world, step.clone()).is_err() {
            let refused = cx.keep_edit(step);
            debug_assert!(refused.is_err(), "refused in a copy: {refused:?}");
        }
    });
}

/// The operations of `author`'s last edit of the world in `cx`'s place, as its log applied them.
fn last(cx: &Context, author: &str) -> Vec<Operation> {
    let edit = log_of(cx, author).and_then(Log::undoable);
    edit.map(<[Operation]>::to_vec).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::super::{Offered, Stack};
    use super::*;
    use crate::{EntityId, TileMap, Transform, World};

    fn offer_now(stack: &mut Stack, cx: &mut Context, edit: Edit, play: bool) -> Result<Done> {
        match stack.offer(cx, edit, play) {
            Offered::Now(done) => done,
            Offered::Later(_) => unreachable!("local stack applies immediately"),
        }
    }

    fn set_x(entity: EntityId, x: f64) -> Operation {
        Operation::Set {
            entity,
            component: "Transform".into(),
            path: "translation.x".to_owned(),
            value: Value::F64(x),
        }
    }

    fn x_of(world: &World, id: EntityId) -> f64 {
        let entity = world.entity(id).expect("alive");
        let transform = world.get::<Transform>(entity).expect("transform");
        transform.translation.x
    }

    fn playing<const N: usize>() -> (Stack, Context, [EntityId; N]) {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let ids = std::array::from_fn(|_| {
            let entity = cx.world_mut().spawn(Transform::IDENTITY);
            cx.world().id(entity).expect("alive")
        });
        stack.attach(&mut cx).expect("attached");
        stack.play(&mut cx, 0);
        (stack, cx, ids)
    }

    fn positions(cx: &Context, id: EntityId) -> (f64, f64) {
        let held = &cx.dev.edited.as_ref().expect("held").world;
        (x_of(cx.world(), id), x_of(held, id))
    }

    fn apply(author: &str, operation: Operation) -> Edit {
        Edit::Apply {
            author: author.to_owned(),
            operations: vec![operation],
        }
    }

    fn undo(force: bool) -> Edit {
        Edit::Undo {
            author: "a".into(),
            force,
        }
    }

    fn redo(force: bool) -> Edit {
        Edit::Redo {
            author: "a".into(),
            force,
        }
    }

    /// Switching between the playing copy and both worlds starts a new entry even within
    /// a gesture. Undo and redo step each entry only in the worlds it reached.
    #[test]
    fn mixed_play_flags_in_amend_and_append_keep_copy_and_edited_world_in_sync() {
        let (mut stack, mut cx, [id]) = playing();
        let amend = |gesture, x| Edit::Amend {
            author: "a".into(),
            gesture,
            operations: vec![set_x(id, x)],
        };
        let append = |x| Edit::Append {
            author: "a".into(),
            operations: vec![set_x(id, x)],
        };
        let mut check = |edit, play, expected| {
            offer_now(&mut stack, &mut cx, edit, play).expect("applied");
            assert_eq!(positions(&cx, id), expected);
            assert!(stack.take_not_kept().is_none());
        };
        check(amend(1, 1.0), true, (1.0, 0.0));
        check(amend(1, 2.0), false, (2.0, 2.0));
        check(amend(1, 3.0), false, (3.0, 3.0));
        check(undo(false), false, (1.0, 0.0));
        check(undo(false), false, (0.0, 0.0));
        check(redo(false), false, (1.0, 0.0));
        check(redo(false), false, (3.0, 3.0));
        check(undo(false), false, (1.0, 0.0));
        check(undo(false), false, (0.0, 0.0));

        check(amend(2, 4.0), false, (4.0, 4.0));
        check(amend(2, 5.0), true, (5.0, 4.0));
        check(undo(false), false, (4.0, 4.0));
        check(undo(false), false, (0.0, 0.0));

        check(apply("a", set_x(id, 6.0)), true, (6.0, 0.0));
        check(append(7.0), false, (7.0, 7.0));
        check(undo(false), false, (6.0, 0.0));
        check(undo(false), false, (0.0, 0.0));

        // A NaN is no number's equal, itself included, yet the two undos are of one edit.
        offer_now(&mut stack, &mut cx, apply("a", set_x(id, f64::NAN)), false).expect("applied");
        offer_now(&mut stack, &mut cx, undo(false), false).expect("undone");
        assert!(stack.take_not_kept().is_none());
        assert_eq!(positions(&cx, id), (0.0, 0.0));

        let mut check = |edit, play, expected| {
            offer_now(&mut stack, &mut cx, edit, play).expect("applied");
            assert_eq!(positions(&cx, id), expected);
            assert!(stack.take_not_kept().is_none());
        };
        check(apply("a", set_x(id, 8.0)), false, (8.0, 8.0));
        check(append(9.0), true, (9.0, 8.0));
        check(undo(false), false, (8.0, 8.0));
        check(undo(false), false, (0.0, 0.0));
        check(redo(false), false, (8.0, 8.0));
        check(redo(false), false, (9.0, 8.0));
        assert_eq!(stack.stop(&mut cx), Some(0));
        assert_eq!(x_of(cx.world(), id), 8.0);
        offer_now(&mut stack, &mut cx, undo(false), false).expect("undo after stop");
        assert_eq!(x_of(cx.world(), id), 0.0);
    }

    /// A gesture on a tile map's rows, such as a stroke of the editor's Paint, changes the scene
    /// as edited and the copy in the tiles it changed alone. What the copy's ticks did to the map
    /// stays, and stays the copy's, before the gesture and during it. Undo and redo step the
    /// gesture in both.
    #[test]
    fn a_stroke_on_a_map_the_game_changed_passes_only_its_own_tiles() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let map = TileMap {
            tiles: ["####", "####"].map(String::from).to_vec(),
            ..TileMap::default()
        };
        let entity = cx.world_mut().spawn(map);
        let id = cx.world().id(entity).expect("alive");
        let other = cx.world_mut().spawn(TileMap::default());
        let other = cx.world().id(other).expect("alive");
        stack.attach(&mut cx).expect("attached");
        stack.play(&mut cx, 0);
        let dig = |cx: &mut Context, column, row| {
            let entity = cx.world().entity(id).expect("alive");
            let map = cx.world.get_mut::<TileMap>(entity).expect("a map");
            assert!(map.set(column, row, ' '));
        };
        let paint = |stack: &mut Stack, cx: &mut Context, path: &str, value| {
            let set = Operation::Set {
                entity: id,
                component: "TileMap".into(),
                path: path.to_owned(),
                value,
            };
            let edit = Edit::Amend {
                author: "a".into(),
                gesture: 1,
                operations: vec![set],
            };
            offer_now(stack, cx, edit, false).expect("painted");
            assert!(stack.take_not_kept().is_none());
        };
        let rows = |rows: &[&str]| {
            Value::List(
                rows.iter()
                    .map(|&row| Value::String(row.to_owned()))
                    .collect(),
            )
        };
        let tiles = |world: &World| {
            let entity = world.entity(id).expect("alive");
            world.get::<TileMap>(entity).expect("a map").tiles.clone()
        };
        let held = |cx: &Context| tiles(&cx.dev.edited.as_ref().expect("held").world);

        dig(&mut cx, 1, 0);
        paint(&mut stack, &mut cx, "tiles", rows(&["# #o", "####"]));
        assert_eq!(tiles(cx.world()), ["# #o", "####"]);
        assert_eq!(held(&cx), ["###o", "####"]);
        // Dug as the stroke goes on, which draws on the rows as it found them, and below them.
        dig(&mut cx, 0, 1);
        let stroke = ["# #o", " ##o", "", "  o"];
        paint(
            &mut stack,
            &mut cx,
            "tiles",
            rows(&["# #o", "###o", "", "  o"]),
        );
        assert_eq!(tiles(cx.world()), stroke, "dug still");
        assert_eq!(held(&cx), ["###o", "###o", "", "  o"]);

        offer_now(&mut stack, &mut cx, undo(false), false).expect("undone");
        assert!(stack.take_not_kept().is_none());
        assert_eq!(tiles(cx.world()), ["# ##", "####"]);
        assert_eq!(held(&cx), ["####", "####"]);
        offer_now(&mut stack, &mut cx, redo(false), false).expect("redone");
        assert!(stack.take_not_kept().is_none());
        assert_eq!(tiles(cx.world()), stroke);
        assert_eq!(held(&cx), ["###o", "###o", "", "  o"]);

        // A row typed in the Inspector, a key at a time over the copy's row as it is by then.
        let typed = |stack: &mut Stack, cx: &mut Context, row: &str, kept: &str| {
            paint(stack, cx, "tiles[0]", Value::String(row.to_owned()));
            assert_eq!(held(cx)[0], kept);
        };
        typed(&mut stack, &mut cx, "x #o", "x##o");
        dig(&mut cx, 2, 0);
        for (row, kept) in [("y  o", "y##o"), ("  o", "##o"), ("z  o", "z##o")] {
            typed(&mut stack, &mut cx, row, kept);
        }
        // A row taken out, with a crater above it.
        paint(&mut stack, &mut cx, "tiles", rows(&["z  o", "", "  o"]));

        // Another author's edit of the map as the stroke goes on stays too, in both.
        let set = |entity, path: &str, value| Operation::Set {
            entity,
            component: "TileMap".into(),
            path: path.to_owned(),
            value,
        };
        let row = set(id, "tiles[1]", Value::String("x".to_owned()));
        offer_now(&mut stack, &mut cx, apply("agent", row), false).expect("applied");
        paint(&mut stack, &mut cx, "tiles", rows(&["zo o", "", "  o"]));
        assert_eq!(tiles(cx.world()), ["zo o", "x", "  o"]);
        assert_eq!(held(&cx), ["zo#o", "x", "  o"]);

        // A gesture draws on each map's rows as it last gave them, whichever maps its other edits
        // set, and whether they changed only the copy.
        let mut stroke = |cx: &mut Context, play, sets: &[(EntityId, &[&str])]| {
            let edit = Edit::Amend {
                author: "a".into(),
                gesture: 2,
                operations: (sets.iter())
                    .map(|(map, tiles)| set(*map, "tiles", rows(tiles)))
                    .collect(),
            };
            offer_now(&mut stack, cx, edit, play).expect("painted");
        };
        stroke(&mut cx, false, &[(id, &["####"]), (other, &["####"])]);
        dig(&mut cx, 3, 0);
        stroke(&mut cx, false, &[(other, &["o###"])]);
        stroke(&mut cx, true, &[(other, &["oo##"])]);
        stroke(&mut cx, false, &[(id, &["o###"])]);
        assert_eq!(tiles(cx.world()), ["o## "]);
        stack.stop(&mut cx);
        assert_eq!(tiles(cx.world()), ["o###"]);
    }

    /// A generated map in a context, by its ID.
    fn generated() -> (Context, EntityId) {
        let mut cx = Context::seeded(1);
        let generator = crate::TileGen {
            width: 12,
            height: 8,
            surface: 3,
            ..crate::TileGen::default()
        };
        let map = cx.world_mut().spawn((TileMap::default(), generator));
        let id = cx.world().id(map).expect("alive");
        (cx, id)
    }

    fn tiles_of(world: &World, id: EntityId) -> Vec<String> {
        let entity = world.entity(id).expect("alive");
        world.get::<TileMap>(entity).expect("a map").tiles.clone()
    }

    fn setting(entity: EntityId, component: &'static str, path: &str, value: Value) -> Operation {
        Operation::Set {
            entity,
            component: component.into(),
            path: path.into(),
            value,
        }
    }

    /// A stroke on a generated map as the game plays leaves the scene as edited the map that shows,
    /// though no frame or tick has made that scene's: as the game starts, and once an author gave
    /// the map another seed.
    #[test]
    fn a_stroke_on_a_generated_map_keeps_the_map_that_shows() {
        for seeded in [false, true] {
            let mut stack = Stack::default();
            let (mut cx, id) = generated();
            stack.attach(&mut cx).expect("attached");
            stack.play(&mut cx, 0);
            crate::tile_gen::fill(&mut cx.world);
            if seeded {
                let edit = Edit::Apply {
                    author: "a".into(),
                    operations: vec![setting(id, "TileGen", "seed", Value::UInt(99))],
                };
                offer_now(&mut stack, &mut cx, edit, false).expect("set");
                crate::tile_gen::fill(&mut cx.world);
            }
            let mut rows = tiles_of(cx.world(), id);
            rows[1].replace_range(4..5, "o");
            let value = rows.iter().cloned().map(Value::String).collect();
            let edit = Edit::Amend {
                author: "a".into(),
                gesture: 1,
                operations: vec![setting(id, "TileMap", "tiles", Value::List(value))],
            };
            offer_now(&mut stack, &mut cx, edit, false).expect("painted");
            assert!(stack.take_not_kept().is_none());
            stack.stop(&mut cx);
            crate::tile_gen::fill(&mut cx.world);
            assert_eq!(tiles_of(cx.world(), id), rows, "{seeded}");
        }
    }

    /// An edit in play makes a generated map or sand grid of the scene as edited only where it needs
    /// its tiles or cells, and no other. What that scene then holds is what shows in the copy.
    #[test]
    fn an_edit_in_play_makes_only_the_maps_it_needs() {
        let mut stack = Stack::default();
        let (mut cx, drawn) = generated();
        let [bare, copied, left] = [1, 2, 3].map(|seed| {
            let generator = crate::TileGen {
                seed,
                width: 6,
                height: 4,
                surface: 1,
                ..crate::TileGen::default()
            };
            let map = (Transform::IDENTITY, TileMap::default(), generator);
            let map = cx.world_mut().spawn(map);
            cx.world().id(map).expect("alive")
        });
        let wood = crate::SandMaterial {
            name: "wood".into(),
            motion: crate::SandMotion::Static,
            ..crate::SandMaterial::default()
        };
        let floor = crate::SandShape {
            material: "wood".into(),
            form: crate::SandForm::Rect {
                x: 0,
                y: 1,
                width: 4,
                height: 1,
            },
            ..crate::SandShape::default()
        };
        let grid = cx.world_mut().spawn(crate::Sand {
            width: 4,
            height: 2,
            materials: vec![crate::SandMaterial::default(), wood],
            shapes: vec![floor],
            ..crate::Sand::default()
        });
        let grid = cx.world().id(grid).expect("alive");
        let cells = |world: &World| {
            let sand = world
                .entity(grid)
                .and_then(|it| world.get::<crate::Sand>(it));
            let cells = &sand.expect("a grid").cells;
            [0, 1].map(|y| cells.material(0, y))
        };
        stack.attach(&mut cx).expect("attached");
        stack.play(&mut cx, 0);
        crate::tile_gen::fill(&mut cx.world);
        let copy = EntityId::new(7).expect("an ID");
        let maps = [drawn, bare, copied, left, copy];
        let mut edit = |cx: &mut Context, edit| {
            offer_now(&mut stack, cx, edit, false).expect("applied");
            assert!(stack.take_not_kept().is_none());
            let world = &cx.dev.edited.as_ref().expect("held").world;
            let made = |id: &EntityId| {
                let map = world.entity(*id).and_then(|it| world.get::<TileMap>(it));
                map.is_some_and(|map| !map.tiles.is_empty())
            };
            maps.into_iter().filter(made).collect::<Vec<_>>()
        };
        let seed = |id, seed| setting(id, "TileGen", "seed", Value::UInt(seed));
        let row = |id| setting(id, "TileMap", "tiles[1]", Value::String("oooooo".into()));
        let remove = |component: &'static str| Operation::Remove {
            entity: bare,
            component: component.into(),
        };
        let columns = setting(left, "TileMap", "columns", Value::UInt(9));
        for set in [set_x(left, 1.0), seed(left, 9), columns] {
            assert_eq!(edit(&mut cx, apply("a", set)), []);
        }
        assert_eq!(edit(&mut cx, undo(false)), []);
        assert_eq!(edit(&mut cx, apply("a", row(drawn))), [drawn]);
        // A map given back once its generator has gone.
        assert_eq!(edit(&mut cx, apply("a", remove("TileMap"))), [drawn]);
        assert_eq!(edit(&mut cx, apply("b", remove("TileGen"))), [drawn]);
        assert_eq!(edit(&mut cx, undo(false)), [drawn, bare]);
        // A row of a map that the same edit copies.
        let duplicate = Operation::Duplicate {
            entity: copied,
            copies: vec![copy],
        };
        let both = |operations| Edit::Apply {
            author: "a".into(),
            operations,
        };
        edit(&mut cx, both(vec![duplicate, row(copy)]));
        // A seed that a drawn map has had, and its tiles haven't.
        edit(&mut cx, both(vec![row(copied), seed(copied, 9)]));
        edit(&mut cx, undo(false));
        edit(&mut cx, apply("a", seed(copied, 9)));
        // A drawn map notes another seed, so what a save in play writes warns at no load.
        edit(&mut cx, apply("a", seed(drawn, 9)));
        let edited = &cx.dev.edited.as_ref().expect("held").world;
        let root = edited.entity(drawn).expect("alive");
        let text = edited.save_scene(&[root]).expect("saved");
        let logged = crate::testing::logged();
        let mut loaded = edited.emptied();
        loaded.load_scene(&text).expect("loaded");
        crate::tile_gen::fill(&mut loaded);
        assert_eq!(logged.codes.try_iter().collect::<Vec<_>>(), [""; 0]);
        assert_eq!(tiles_of(&loaded, drawn), tiles_of(cx.world(), drawn));
        // No edit needed the grid's cells until its shapes go, which leave what they painted.
        assert_eq!(cells(edited), [None; 2]);
        let none = setting(grid, "Sand", "shapes", Value::List(Vec::new()));
        edit(&mut cx, apply("a", none));
        assert_eq!(cells(cx.world()), [Some(0), Some(1)]);

        let shown = maps.map(|id| tiles_of(cx.world(), id));
        assert_eq!(shown[4][1], "oooooo");
        stack.stop(&mut cx);
        crate::tile_gen::fill(&mut cx.world);
        crate::sand::show(&mut cx.world);
        assert_eq!(maps.map(|id| tiles_of(cx.world(), id)), shown);
        assert_eq!(cells(cx.world()), [Some(0), Some(1)]);
    }

    /// Edits of a generated map between two ticks leave it alike whether a frame drew between them,
    /// as in a run, or none did, as in its replay.
    #[test]
    fn edits_leave_a_generated_map_alike_without_frames() {
        let run = |frames: bool| {
            let (mut cx, id) = generated();
            crate::tile_gen::fill(&mut cx.world);
            let row = Value::String("oooooooooooo".into());
            let sets = [
                setting(id, "TileGen", "seed", Value::UInt(99)),
                setting(id, "TileMap", "tiles[1]", row),
            ];
            for set in sets {
                let edit = Edit::Apply {
                    author: "a".into(),
                    operations: vec![set],
                };
                cx.apply_edit(edit).expect("applied");
                if frames {
                    cx.draw_world(1.0, 0.0, 0);
                }
            }
            crate::tile_gen::fill(&mut cx.world);
            (tiles_of(cx.world(), id), cx.world().hash())
        };
        assert_eq!(run(true), run(false));
    }

    fn check_dropped(cx: &Context, remaining: usize) {
        let log = log_of(cx, "a").expect("author log");
        assert_eq!((log.edits().len(), log.undone().len()), (0, remaining));
        assert_eq!(
            cx.dev.edited.as_ref().expect("held").played,
            [("a".to_owned(), 0)],
            "the next edit of the copy alone moved to index zero"
        );
    }

    /// A refused undo drops the create. The next redo stays in the copy and the one after
    /// it reaches both worlds.
    #[test]
    fn refused_undo_drop_shifts_played_indices_so_redo_reaches_edited_world() {
        let (mut stack, mut cx, [target, child]) = playing();
        let create = Operation::Create {
            entity: None,
            parent: None,
            components: Vec::new(),
        };
        let Done::Applied(created) =
            offer_now(&mut stack, &mut cx, apply("a", create), false).expect("created")
        else {
            unreachable!("apply returns Applied")
        };
        let [parent] = created[..] else {
            panic!("expected one parent")
        };
        let reparent = Operation::Reparent {
            entity: child,
            parent: Some(parent),
        };
        offer_now(&mut stack, &mut cx, apply("b", reparent), false).expect("reparented");

        offer_now(&mut stack, &mut cx, apply("a", set_x(target, 1.0)), true).expect("copy");
        assert_eq!(positions(&cx, target), (1.0, 0.0));
        offer_now(&mut stack, &mut cx, apply("a", set_x(target, 2.0)), false).expect("both");
        assert_eq!(positions(&cx, target), (2.0, 2.0));
        for expected in [(1.0, 0.0), (0.0, 0.0)] {
            offer_now(&mut stack, &mut cx, undo(false), false).expect("undo");
            assert_eq!(positions(&cx, target), expected);
        }
        // Force skips the conflict with b, but the parent still has a child.
        let error = offer_now(&mut stack, &mut cx, undo(true), false).expect_err("has child");
        assert_eq!(error.code(), "ecs.has_children");
        check_dropped(&cx, 2);
        for world in [cx.world(), &cx.dev.edited.as_ref().expect("held").world] {
            let kid = world.entity(child).expect("still alive");
            assert_eq!(
                world.parent(kid).expect("alive"),
                Some(world.entity(parent).expect("parent"))
            );
        }
        for expected in [(1.0, 0.0), (2.0, 2.0)] {
            offer_now(&mut stack, &mut cx, redo(false), false).expect("redo");
            assert_eq!(positions(&cx, target), expected);
            assert!(stack.take_not_kept().is_none());
        }
    }

    #[test]
    fn a_refused_step_in_play_leaves_the_authored_edit_alone() {
        for doing_undo in [true, false] {
            let (mut stack, mut cx, [id]) = playing();
            offer_now(&mut stack, &mut cx, apply("a", set_x(id, 1.0)), false).unwrap();
            if !doing_undo {
                offer_now(&mut stack, &mut cx, undo(false), false).unwrap();
            }
            let delete = apply("b", Operation::Delete { entity: id });
            offer_now(&mut stack, &mut cx, delete, true).unwrap();
            let step = || if doing_undo { undo(false) } else { redo(false) };
            let error = offer_now(&mut stack, &mut cx, step(), false).unwrap_err();
            assert_eq!(error.code(), "ecs.no_entity");
            let expected = if doing_undo { 1.0 } else { 0.0 };
            assert_eq!(x_of(&cx.dev.edited.as_ref().unwrap().world, id), expected);
            stack.stop(&mut cx);
            offer_now(&mut stack, &mut cx, step(), false).unwrap();
            assert_eq!(x_of(cx.world(), id), 1.0 - expected);
        }
    }

    /// An undo that the copy drops, because its game took out what the edit's entity was under,
    /// stays in the scene as edited where another author's edit took that out. So it still brings
    /// the entity back once the copy stops.
    #[test]
    fn an_undo_that_the_copy_drops_stays_where_the_scene_waits_for_an_entity() {
        let (mut stack, mut cx, [top, up, under]) = playing();
        let reparent = |entity, parent| Operation::Reparent {
            entity,
            parent: Some(parent),
        };
        let delete = |entity| Operation::Delete { entity };
        for (author, operation) in [
            ("b", reparent(up, top)),
            ("b", reparent(under, up)),
            ("a", delete(under)),
        ] {
            offer_now(&mut stack, &mut cx, apply(author, operation), false).expect("applied");
        }
        let gone = cx.world().entity(up).expect("alive");
        cx.world.despawn(gone).expect("alive");
        offer_now(&mut stack, &mut cx, apply("b", delete(top)), false).expect("deleted");
        let error = offer_now(&mut stack, &mut cx, undo(false), false).expect_err("gone");
        assert_eq!(error.code(), "ecs.no_entity");

        stack.stop(&mut cx);
        let error = offer_now(&mut stack, &mut cx, undo(false), false).expect_err("out");
        assert_eq!(error.code(), "ops.entity_out");
        let theirs = Edit::Undo {
            author: "b".into(),
            force: false,
        };
        for edit in [theirs, undo(false)] {
            offer_now(&mut stack, &mut cx, edit, false).expect("undone");
        }
        assert!(cx.world().entity(under).is_some());
    }

    /// A refused redo drops an edit to a deleted entity. The next redo stays in the copy.
    #[test]
    fn refused_redo_drop_shifts_later_played_indices() {
        let (mut stack, mut cx, [doomed, target]) = playing();
        offer_now(&mut stack, &mut cx, apply("a", set_x(doomed, 1.0)), false).expect("both");
        offer_now(&mut stack, &mut cx, apply("a", set_x(target, 2.0)), true).expect("copy");
        assert_eq!(positions(&cx, target), (2.0, 0.0));
        offer_now(&mut stack, &mut cx, undo(false), false).expect("undo copy");
        assert_eq!(positions(&cx, target), (0.0, 0.0));
        assert_eq!(positions(&cx, doomed), (1.0, 1.0));
        offer_now(&mut stack, &mut cx, undo(false), false).expect("undo both");
        assert_eq!(positions(&cx, doomed), (0.0, 0.0));

        let delete = apply("b", Operation::Delete { entity: doomed });
        offer_now(&mut stack, &mut cx, delete, false).expect("deleted");
        let error = offer_now(&mut stack, &mut cx, redo(true), false).expect_err("deleted");
        assert_eq!(error.code(), "ecs.no_entity");
        check_dropped(&cx, 1);
        offer_now(&mut stack, &mut cx, redo(false), false).expect("redo copy");
        assert_eq!(positions(&cx, target), (2.0, 0.0));
        assert!(stack.take_not_kept().is_none());
        assert!(cx.world().entity(doomed).is_none());
        assert_eq!(stack.stop(&mut cx), Some(0));
        assert!(cx.world().entity(doomed).is_none());
        assert_eq!(x_of(cx.world(), target), 0.0);
    }

    #[test]
    fn local_inspector_play_only_edits_stay_in_the_playing_copy() {
        use crate::Inspector;
        use crate::inspector::Play;

        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let entity = cx.world_mut().spawn(Transform::IDENTITY);
        let id = cx.world().id(entity).expect("alive");

        let inspector = Inspector::default();
        let link = inspector.link();
        stack.push_overlay(inspector);
        stack.attach(&mut cx).expect("attached");
        stack.play(&mut cx, 0);

        let egui = crate::egui_context();
        let mut dock = crate::dock::Dock::new(None, crate::chrome::Chrome::Os, None, false, &[]);
        let mut pump = |stack: &mut Stack, cx: &mut Context| {
            let mut output = egui.run_ui(egui::RawInput::default(), |root| {
                dock.begin(root);
                stack.dev_ui(cx, &mut crate::DevUi::new(root, &mut dock));
                dock.end(root);
            });
            output.textures_delta.clear();
            stack.author(cx);
            stack.update(cx, std::time::Duration::ZERO);
        };

        for (mode, x, kept) in [
            (Play::CopyOnly, 5.0, 0.0),
            (Play::Kept, 9.0, 9.0),
            (Play::CopyOnly, 14.0, 9.0),
        ] {
            link.playing(mode);
            link.set(id, "Transform", "translation.x", Value::F64(x));
            pump(&mut stack, &mut cx);
            assert_eq!(positions(&cx, id), (x, kept));
            assert!(stack.take_not_kept().is_none());
        }

        assert!(stack.stop(&mut cx).is_some());
        assert_eq!(
            x_of(cx.world(), id),
            9.0,
            "stop keeps Play::Kept edit and discards Play::CopyOnly edits"
        );
    }
}
