//! Revision checks, previews and receipts for local edits.

use gg_api::{Applied, Change, EditTarget, Failure, FieldWrite};
use tracing::dispatcher::with_default;

use super::{Api, Stamp, failure};
use crate::codes;
use crate::ecs::{Log, Operation};
use crate::edits::{Authors, Done, Edit, rows};
use crate::layer::Stack;
use crate::{Context, World, scene_files};

impl Api {
    /// Check before asset loading, author history or the recovery log sees the request.
    pub(super) fn guard(
        &self,
        cx: &Context,
        stack: &Stack,
        asked: &gg_api::Apply,
    ) -> Result<(), Failure> {
        if asked.if_revision.is_none() && !asked.preview {
            return Ok(());
        }
        if stack.is_peer() {
            return Err(Failure::new(
                codes::NET_NO_EDIT,
                "a preview or revision check needs a local game without peers",
            ));
        }
        if let Some(revision) = &asked.if_revision
            && *revision != self.stamp(cx).to_string()
        {
            return Err(Failure::new(
                codes::API_STALE_REVISION,
                "the run, world, code or edits changed since this read. Read again before editing.",
            ));
        }
        if asked.play && cx.dev.edited.is_none() {
            return Err(Failure::new(
                codes::API_STALE_REVISION,
                "this edit requires a playing copy",
            ));
        }
        Ok(())
    }

    /// Use the same log as an apply. The live log's operations carry any IDs it drew into
    /// the second world, just as a committed edit does.
    pub(super) fn preview(
        &self,
        cx: &mut Context,
        ticks: u64,
        author: &str,
        operations: Vec<Operation>,
        play: bool,
    ) -> Result<Applied, Failure> {
        let _zone = gg_core::zone!();
        let mut live = cx.world().clone();
        // The edit makes the generated maps it needs first, and logs what that finds.
        let quiet = tracing::Dispatch::none();
        let make_maps = |world: &mut World, operations: &[Operation]| {
            let maps = rows::maps_of(world, operations);
            with_default(&quiet, || rows::make_maps(world, &maps));
        };
        make_maps(&mut live, &operations);
        let mut authors = Authors::default();
        let edit = Edit::Apply {
            author: author.to_owned(),
            operations,
        };
        let Done::Applied(ids) = authors.edit(&mut live, edit).map_err(|e| failure(&e))? else {
            unreachable!("an apply never steps history")
        };
        let log = last(&authors, &live, author);
        let passes = cx.dev.edited.is_some() && !play;
        let not_kept = passes.then(|| cx.keeper()).and_then(|keeper| {
            let error = match keeper {
                Ok(keeper) => {
                    let operations = log.undoable().expect("a nonempty edit").to_vec();
                    let mut authored = cx.kept_world(keeper).clone();
                    make_maps(&mut authored, &operations);
                    Log::default().apply_all(&mut authored, operations).err()?
                }
                Err(error) => error,
            };
            Some(Failure::new(
                codes::PLAY_NOT_KEPT,
                format!("the scene as edited would refuse the edit. {error:#}"),
            ))
        });
        let kept_in = cx.kept_in().filter(|_| passes && not_kept.is_none());
        let kept_in = kept_in.map(str::to_owned);
        let stamp = self.stamp(cx);
        let mut change = receipt(cx, ticks, author, stamp, stamp, play || not_kept.is_some());
        change.preview = true;
        record(&mut change, log);
        Ok(Applied {
            ticks,
            entities: ids.iter().map(ToString::to_string).collect(),
            edit: None,
            pid: None,
            kept_in,
            not_kept,
            change: Some(change),
        })
    }

    pub(super) fn committed(
        &self,
        cx: &mut Context,
        ticks: u64,
        author: &str,
        before: Stamp,
        play_only: bool,
    ) -> Change {
        let mut change = receipt(cx, ticks, author, before, self.stamp(cx), play_only);
        let log = last(&cx.scene.authors, cx.world(), author);
        change.undo = Some(log.first() + log.edits().len());
        record(&mut change, log);
        change
    }
}

fn last<'a>(authors: &'a Authors, world: &'a World, client: &str) -> &'a Log {
    authors
        .logs(world)
        .find_map(|(name, log)| (name == client).then_some(log))
        .expect("a successful local edit with operations has an author log")
}

fn receipt(
    cx: &mut Context,
    ticks: u64,
    author: &str,
    before: Stamp,
    after: Stamp,
    play_only: bool,
) -> Change {
    let target = if cx.dev.edited.is_none() {
        EditTarget::Current
    } else if play_only {
        EditTarget::Play
    } else {
        EditTarget::Both
    };
    Change {
        before: before.to_string(),
        revision: after.to_string(),
        target,
        preview: false,
        author: author.to_owned(),
        scene: scene_files::edited_file(cx).map(|file| file.author.clone()),
        unsaved: match cx.kept_in().map(str::to_owned) {
            Some(scene) => scene_files::kept_unsaved(cx).contains(&scene),
            None => scene_files::unsaved(cx, ticks),
        },
        targets: Vec::new(),
        targets_more: 0,
        fields: Vec::new(),
        fields_more: 0,
        undo: None,
    }
}

fn record(change: &mut Change, log: &Log) {
    const LIMIT: usize = 64;
    let operations = log.undoable().expect("an edit was applied");
    change.targets = operations
        .iter()
        .take(LIMIT)
        .map(|op| {
            op.entity()
                .expect("an applied operation has an ID")
                .to_string()
        })
        .collect();
    change.targets_more = u32::try_from(operations.len().saturating_sub(LIMIT)).unwrap_or(u32::MAX);
    let mut fields = log.undoable_fields();
    change.fields = fields
        .by_ref()
        .take(LIMIT)
        .map(|(id, component, path)| FieldWrite {
            id: id.to_string(),
            component: component.to_owned(),
            path: path.to_owned(),
        })
        .collect();
    change.fields_more = u32::try_from(fields.count()).unwrap_or(u32::MAX);
}
