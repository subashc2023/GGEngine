//! Authors' edits that pass through a playing copy to the world as edited ([`Stack::play`]).
//!
//! Because they pass, `stop` keeps them and a scene save writes them, while what the copy's ticks
//! did is dropped. An edit of only the copy (the API's `play`) passes nothing. Undoing or redoing
//! such an edit passes nothing either.

use std::cmp::Ordering;
use std::mem;

use gg_core::{Error, Result};
use tracing::warn;

use super::Context;
#[cfg(doc)]
use super::Stack;
use crate::codes;
use crate::ecs::{Log, Operation};
use crate::edits::{Done, Edit};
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
}

impl Through {
    /// Notes the copy's log before it takes `edit`.
    ///
    /// Returns `None` while no copy plays, and for an edit no author makes. `play` marks an edit of
    /// only the copy. If an amend or append switches between the copy alone and both worlds, this
    /// seals the prior gesture or converts the append into a standalone apply so it doesn't merge
    /// into an entry belonging to only one side.
    pub(crate) fn before(cx: &mut Context, edit: &mut Edit, play: bool) -> Option<Self> {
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
        let top_played = done.checked_sub(1).is_some_and(|at| {
            let played = &cx.dev.edited.as_ref().expect("a copy plays").played;
            played.iter().any(|(by, on)| by == author && *on == at)
        });
        if done > 0 && top_played != play {
            match edit {
                Edit::Amend { author, .. } => {
                    cx.scene.authors.seal(author);
                    if let Some(edited) = cx.dev.edited.as_mut() {
                        edited.authors.seal(author);
                    }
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
        let log = log_of(cx, edit.author());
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
        })
    }

    /// Passes the edit through to the world as edited, in the way `done` says the copy took it.
    ///
    /// It warns `play.not_kept` where the world as edited refuses the edit. What passes:
    ///
    /// - An apply, append or amend the copy took passes as the copy's log applied it, with the IDs
    ///   its creates and duplicates drew.
    /// - An append the copy refused dropped the edit it added to. The append passes as an undo of
    ///   that edit.
    /// - An undo or redo, stepped by the copy or refused and dropped, passes where the world as
    ///   edited would step the same edit the copy's log did. The two logs step alike only as far as
    ///   edits passed alike. The copy's log starts as a copy of the other at `play`, and the world
    ///   as edited may refuse what the copy took.
    ///
    /// Nothing passes once the copy's ticks have changed scene, because the two worlds' entities
    /// then belong to different scenes. Nothing passes for an edit of only the copy, or for an undo
    /// or redo of one. The copy's log has such an edit at the place `Edited::played` keeps.
    ///
    /// Returns the refusal it warned of, `play.not_kept`, for an edit the copy took and the world
    /// as edited didn't.
    pub(crate) fn pass(self, cx: &mut Context, done: &Result<Done>) -> Option<Error> {
        let took = done.is_ok();
        let undo = matches!(self.edit, Edit::Undo { .. });
        let changes = cx.world().scene_changes();
        let author = self.edit.author();
        let (first, now, held) = log_of(cx, author).map_or((0, 0, 0), |log| {
            let now = log.first() + log.edits().len();
            (log.first(), now, now + log.undone().len())
        });
        let edited = cx.dev.edited.as_mut().expect("a copy plays");
        // Any edit except an amend ends its author's gesture in the copy, refused or not
        // (`Authors::edit`). So the gesture ends in the world as edited too, passed or not.
        if !matches!(self.edit, Edit::Amend { .. }) {
            edited.authors.seal(author);
        }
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
        if edited.world.scene_changes() != changes {
            if !matches!(done, Ok(Done::Applied(_) | Done::Stepped(Some(_)))) {
                return None;
            }
            let author = self.edit.author();
            let message = format!(
                "the playing copy has changed scene, so an edit of {author}'s doesn't pass \
                 through to the world as edited, whose entities are another scene's: a stop \
                 brings that world back without it, and a scene save leaves it out"
            );
            warn!(code = codes::PLAY_NOT_KEPT.as_str(), author, "{message}");
            return Some(Error::new(codes::PLAY_NOT_KEPT, message));
        }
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
                if kept || !steps(cx, &author, true, &base) {
                    return None;
                }
                // Forced, because the copy rolled it back over any later set.
                Edit::Undo {
                    author,
                    force: true,
                }
            }
            amend @ Edit::Amend { .. } if took => amend,
            Edit::Undo { author, force } | Edit::Redo { author, force } => {
                // The copy's log keeps the edit if a scene change or another author's later set
                // refused the step. It drops the edit if anything else refused it.
                let kept = done.as_ref().is_err_and(|error| {
                    let code = error.code();
                    code == gg_world::codes::OPS_SCENE_CHANGED
                        || code == gg_world::codes::OPS_OVERWRITES
                });
                let next = self.next.filter(|_| !kept)?;
                if !steps(cx, &author, undo, &next) {
                    if !matches!(done, Ok(Done::Stepped(Some(_)))) {
                        return None;
                    }
                    let step = if undo { "undo" } else { "redo" };
                    let message = format!(
                        "the playing copy's {step} doesn't pass through to the world as edited, \
                         which would step another edit of {author}'s: a stop brings that world \
                         back as it is, and a scene save writes it so"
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
        let author = edit.author().to_owned();
        let applied = |cx: &mut Context, edit| cx.apply_edit(edit);
        let refused = cx.in_edited(|cx| {
            let before = cx.world().author_steps();
            let done = scene_files::edit_open(cx, edit, applied);
            if cx.world().author_steps() != before {
                cx.dev.counts.authored += 1;
            }
            done.err()
        });
        let error = refused.flatten()?;
        // Entities code spawned as the copy played, such as a round's, belong only to the copy.
        let why = if error.code() == gg_world::codes::ECS_NO_ENTITY {
            ", as the entity is the playing copy's alone, such as one its code spawned"
        } else {
            ""
        };
        let message = format!(
            "the playing copy took an edit of {author}'s that the world as edited refuses{why}: a \
             stop brings that world back without it, and a scene save leaves it out. {error:#}"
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

/// `author`'s log of the world in `cx`'s place.
fn log_of<'a>(cx: &'a Context, author: &str) -> Option<&'a Log> {
    let mut logs = cx.scene.authors.logs(cx.world());
    logs.find(|(name, _)| *name == author).map(|(_, log)| log)
}

/// Whether `author`'s log in the world as edited would undo, or else redo, an edit of `operations`.
fn steps(cx: &Context, author: &str, undo: bool, operations: &[Operation]) -> bool {
    let edited = cx.dev.edited.as_ref().expect("a copy plays");
    let mut logs = edited.authors.logs(&edited.world);
    let log = logs.find(|(name, _)| *name == author).map(|(_, log)| log);
    log.and_then(if undo { Log::undoable } else { Log::redoable }) == Some(operations)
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
    use crate::reflect::Value;
    use crate::{EntityId, Transform, World};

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

    /// Mixing `play = true` and `play = false` within one gesture (`Amend`) or across an `Append`
    /// separates the entries cleanly instead of merging across the copy/edited boundary.
    #[test]
    fn mixed_play_flags_in_amend_and_append_keep_copy_and_edited_world_in_sync() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let entity = cx.world_mut().spawn(Transform::IDENTITY);
        let id = cx.world().id(entity).expect("alive");
        stack.attach(&mut cx).expect("attached");
        stack.play(&mut cx, 0);

        let edited_x = |cx: &Context| x_of(&cx.dev.edited.as_ref().expect("held").world, id);

        // Direction 1: `play = true` gesture followed by `play = false` amend in same gesture.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Amend {
                author: "a".to_owned(),
                gesture: 1,
                operations: vec![set_x(id, 1.0)],
            },
            true,
        )
        .expect("play amend");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (1.0, 0.0));
        assert!(stack.take_not_kept().is_none());

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Amend {
                author: "a".to_owned(),
                gesture: 1,
                operations: vec![set_x(id, 2.0)],
            },
            false,
        )
        .expect("shared amend");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (2.0, 2.0));
        assert!(stack.take_not_kept().is_none());

        // Continuing the `play = false` gesture amends the shared entry in both worlds.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Amend {
                author: "a".to_owned(),
                gesture: 1,
                operations: vec![set_x(id, 3.0)],
            },
            false,
        )
        .expect("shared amend continues");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (3.0, 3.0));
        assert!(stack.take_not_kept().is_none());

        // Undoing steps back the shared entry in both worlds, then the play-only entry in copy.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo shared");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (1.0, 0.0));
        assert!(stack.take_not_kept().is_none());

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo play-only");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (0.0, 0.0));
        assert!(stack.take_not_kept().is_none());

        // Direction 2: `play = false` gesture followed by `play = true` amend in same gesture.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Amend {
                author: "a".to_owned(),
                gesture: 2,
                operations: vec![set_x(id, 4.0)],
            },
            false,
        )
        .expect("shared amend 2");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (4.0, 4.0));

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Amend {
                author: "a".to_owned(),
                gesture: 2,
                operations: vec![set_x(id, 5.0)],
            },
            true,
        )
        .expect("play amend 2");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (5.0, 4.0));
        assert!(stack.take_not_kept().is_none());

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo play-only 2");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (4.0, 4.0));
        assert!(stack.take_not_kept().is_none());

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo shared 2");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (0.0, 0.0));
        assert!(stack.take_not_kept().is_none());

        // Mixed `Append`: `play = true` Apply followed by `play = false` Append.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "a".to_owned(),
                operations: vec![set_x(id, 6.0)],
            },
            true,
        )
        .expect("play apply");
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Append {
                author: "a".to_owned(),
                operations: vec![set_x(id, 7.0)],
            },
            false,
        )
        .expect("shared append");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (7.0, 7.0));
        assert!(stack.take_not_kept().is_none());

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo shared append");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (6.0, 0.0));
        assert!(stack.take_not_kept().is_none());

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo play apply");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (0.0, 0.0));
        assert!(stack.take_not_kept().is_none());

        // Mixed `Append`: `play = false` Apply followed by `play = true` Append.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "a".to_owned(),
                operations: vec![set_x(id, 8.0)],
            },
            false,
        )
        .expect("shared apply");
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Append {
                author: "a".to_owned(),
                operations: vec![set_x(id, 9.0)],
            },
            true,
        )
        .expect("play append");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (9.0, 8.0));
        assert!(stack.take_not_kept().is_none());

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo play append");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (8.0, 8.0));
        assert!(stack.take_not_kept().is_none());

        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo shared apply");
        assert_eq!((x_of(cx.world(), id), edited_x(&cx)), (0.0, 0.0));
        assert!(stack.take_not_kept().is_none());
    }

    /// A refused undo that drops E0 shifts undone entries (E1, E2) down by one, so redoing
    /// play-only E1 stays in the copy and redoing normal E2 still passes through to `edited.world`.
    #[test]
    fn refused_undo_drop_shifts_played_indices_so_redo_reaches_edited_world() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let target = cx.world_mut().spawn(Transform::IDENTITY);
        let child = cx.world_mut().spawn(Transform::IDENTITY);
        let target_id = cx.world().id(target).expect("alive");
        let child_id = cx.world().id(child).expect("alive");
        stack.attach(&mut cx).expect("attached");
        stack.play(&mut cx, 0);

        let edited_x = |cx: &Context| {
            let world = &cx.dev.edited.as_ref().expect("held").world;
            x_of(world, target_id)
        };

        // E0 (normal): author "a" creates a parent entity.
        let Done::Applied(created) = offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "a".to_owned(),
                operations: vec![Operation::Create {
                    entity: None,
                    parent: None,
                    components: Vec::new(),
                }],
            },
            false,
        )
        .expect("E0 created") else {
            unreachable!("apply returns Applied");
        };
        let parent_id = created[0];

        // Author "b" parents `child` under `parent` in both worlds, making E0's undo fail & drop.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "b".to_owned(),
                operations: vec![Operation::Reparent {
                    entity: child_id,
                    parent: Some(parent_id),
                }],
            },
            false,
        )
        .expect("reparented");

        // E1 (play-only) and E2 (normal).
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "a".to_owned(),
                operations: vec![set_x(target_id, 1.0)],
            },
            true,
        )
        .expect("E1 play-only");
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "a".to_owned(),
                operations: vec![set_x(target_id, 2.0)],
            },
            false,
        )
        .expect("E2 normal");
        assert_eq!((x_of(cx.world(), target_id), edited_x(&cx)), (2.0, 2.0));

        // Undo E2, then E1.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo E2");
        assert_eq!((x_of(cx.world(), target_id), edited_x(&cx)), (1.0, 0.0));
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo E1");
        assert_eq!((x_of(cx.world(), target_id), edited_x(&cx)), (0.0, 0.0));

        // Undo E0: forced so it bypasses `ops.overwrites` and drops E0 because `parent` has a
        // child in both worlds.
        assert!(
            offer_now(
                &mut stack,
                &mut cx,
                Edit::Undo {
                    author: "a".to_owned(),
                    force: true,
                },
                false,
            )
            .is_err(),
            "undo E0 fails and drops E0"
        );
        let log = log_of(&cx, "a").expect("author log");
        assert_eq!((log.edits().len(), log.undone().len()), (0, 2));
        assert_eq!(
            cx.dev.edited.as_ref().expect("held").played,
            vec![("a".to_owned(), 0)],
            "E1 shifted from index 1 to index 0"
        );

        // Redo E1: must stay play-only (no change to `edited.world`, no `not_kept`).
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Redo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("redo E1");
        assert_eq!((x_of(cx.world(), target_id), edited_x(&cx)), (1.0, 0.0));
        assert!(stack.take_not_kept().is_none());

        // Redo E2: must pass through to `edited.world`!
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Redo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("redo E2");
        assert_eq!((x_of(cx.world(), target_id), edited_x(&cx)), (2.0, 2.0));
        assert!(stack.take_not_kept().is_none());
    }

    /// A refused redo that drops an undone entry shifts later play-only undone entries down by one
    /// instead of discarding their marker.
    #[test]
    fn refused_redo_drop_shifts_later_played_indices() {
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1);
        let doomed = cx.world_mut().spawn(Transform::IDENTITY);
        let target = cx.world_mut().spawn(Transform::IDENTITY);
        let doomed_id = cx.world().id(doomed).expect("alive");
        let target_id = cx.world().id(target).expect("alive");
        stack.attach(&mut cx).expect("attached");
        stack.play(&mut cx, 0);

        let edited_x = |cx: &Context| {
            let world = &cx.dev.edited.as_ref().expect("held").world;
            x_of(world, target_id)
        };

        // E0 (normal) on `doomed`, E1 (play-only) on `target`.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "a".to_owned(),
                operations: vec![set_x(doomed_id, 1.0)],
            },
            false,
        )
        .expect("E0");
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "a".to_owned(),
                operations: vec![set_x(target_id, 2.0)],
            },
            true,
        )
        .expect("E1");

        // Undo E1, then undo E0.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo E1");
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Undo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("undo E0");

        // Delete `doomed` in both worlds via author "b", so forced redo of E0 fails & drops E0.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Apply {
                author: "b".to_owned(),
                operations: vec![Operation::Delete { entity: doomed_id }],
            },
            false,
        )
        .expect("delete doomed");

        assert!(
            offer_now(
                &mut stack,
                &mut cx,
                Edit::Redo {
                    author: "a".to_owned(),
                    force: true,
                },
                false,
            )
            .is_err(),
            "forced redo of E0 fails and drops E0"
        );
        let log = log_of(&cx, "a").expect("author log");
        assert_eq!((log.edits().len(), log.undone().len()), (0, 1));
        assert_eq!(
            cx.dev.edited.as_ref().expect("held").played,
            vec![("a".to_owned(), 0)],
            "E1 shifted from index 1 to index 0"
        );

        // Redoing E1 must stay play-only and not touch `edited.world`.
        offer_now(
            &mut stack,
            &mut cx,
            Edit::Redo {
                author: "a".to_owned(),
                force: false,
            },
            false,
        )
        .expect("redo E1");
        assert_eq!((x_of(cx.world(), target_id), edited_x(&cx)), (2.0, 0.0));
        assert!(stack.take_not_kept().is_none());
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

        // Play::CopyOnly: local Inspector edit mutates only the playing copy.
        link.playing(Play::CopyOnly);
        link.set(id, "Transform", "translation.x", Value::F64(5.0));
        pump(&mut stack, &mut cx);
        let edited_x = x_of(&cx.dev.edited.as_ref().expect("held").world, id);
        assert_eq!(x_of(cx.world(), id), 5.0);
        assert_eq!(edited_x, 0.0, "CopyOnly must not touch the edited world");

        // Flip to Play::Kept: next edit passes through to both worlds without merging gestures.
        link.playing(Play::Kept);
        link.set(id, "Transform", "translation.x", Value::F64(9.0));
        pump(&mut stack, &mut cx);
        let edited_x = x_of(&cx.dev.edited.as_ref().expect("held").world, id);
        assert_eq!(x_of(cx.world(), id), 9.0);
        assert_eq!(edited_x, 9.0, "Kept edit passes through to edited world");

        // Another CopyOnly edit after Kept is discarded on stop.
        link.playing(Play::CopyOnly);
        link.set(id, "Transform", "translation.x", Value::F64(14.0));
        pump(&mut stack, &mut cx);
        assert_eq!(x_of(cx.world(), id), 14.0);
        assert_eq!(x_of(&cx.dev.edited.as_ref().expect("held").world, id), 9.0);

        assert!(stack.stop(&mut cx).is_some());
        assert_eq!(
            x_of(cx.world(), id),
            9.0,
            "stop keeps Play::Kept edit and discards Play::CopyOnly edits"
        );
    }
}
