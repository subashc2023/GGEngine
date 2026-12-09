//! Authors' edits that pass through a playing copy to the world as edited ([`Stack::play`]).
//!
//! Because they pass, `stop` keeps them and a scene save writes them, while what the copy's ticks
//! did is dropped. An edit of only the copy (the API's `play`) passes nothing. Undoing or redoing
//! such an edit passes nothing either.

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
    /// Whether the edit changes only the copy.
    play: bool,
}

impl Through {
    /// Notes the copy's log before it takes `edit`.
    ///
    /// Returns `None` while no copy plays, and for an edit no author makes. `play` marks an edit of
    /// only the copy.
    pub(crate) fn before(cx: &Context, edit: &Edit, play: bool) -> Option<Self> {
        cx.dev.edited.as_ref()?;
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
            done: log.map_or(0, |log| log.first() + log.edits().len()),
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
        let (now, held) = log_of(cx, author).map_or((0, 0), |log| {
            let now = log.first() + log.edits().len();
            (now, now + log.undone().len())
        });
        let edited = cx.dev.edited.as_mut().expect("a copy plays");
        // Any edit except an amend ends its author's gesture in the copy, refused or not
        // (`Authors::edit`). So the gesture ends in the world as edited too, passed or not.
        if !matches!(self.edit, Edit::Amend { .. }) {
            edited.authors.seal(author);
        }
        // An entry keeps its place in its log as it's undone and redone. A new entry takes the
        // place of the undone entries and drops them. A refused step may drop an entry.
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
        played.retain(|(by, at)| by != author || *at < held);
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
        let refused = cx.in_edited(|cx| scene_files::client_edit(cx, edit, applied).err());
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
