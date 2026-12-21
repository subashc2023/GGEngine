//! The state that answered a request, independent of the last frame submitted.

use std::fmt;

use gg_api::{Observation, WorldKind};

use super::Api;
use crate::Context;
use crate::layer::Stack;
use crate::main_loop::Stepper;
use crate::scene_files;

/// Keep the parts as numbers on the frame path. Only a reply needs their wire form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    pub(super) run: u64,
    pub(super) generation: u64,
    pub(super) code: u64,
    pub(super) edits: u64,
}

impl fmt::Display for Stamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:x}.{:x}.{:x}.{:x}",
            self.run, self.generation, self.code, self.edits
        )
    }
}

impl Api {
    pub(super) fn stamp(&self, cx: &Context) -> Stamp {
        Stamp {
            run: self.shared.run,
            generation: cx.world().serial(),
            code: self.patches + cx.dev.counts.scripts,
            edits: cx.dev.counts.edits,
        }
    }

    pub(super) fn observation(
        &self,
        cx: &Context,
        stack: &Stack,
        stepper: &Stepper,
        view: bool,
    ) -> Observation {
        let stamp = self.stamp(cx);
        let edited = cx.dev.edited.as_ref();
        let world = if edited.is_some() {
            WorldKind::Play
        } else if stepper.stopped() {
            WorldKind::Stopped
        } else {
            WorldKind::Live
        };
        Observation {
            run: stamp.run,
            generation: stamp.generation,
            scene_generation: edited.map_or(stamp.generation, |held| held.world.serial()),
            scene: scene_files::title(cx).map(str::to_owned),
            world,
            ticks: stepper.ticks,
            code: stamp.code,
            authored: cx.dev.counts.authored,
            revision: stamp.to_string(),
            guarded: !stack.is_peer(),
            reload: cx.dev.reload.clone(),
            viewport: self.viewport.revision,
            frame: if view { self.drawn(cx) } else { None },
        }
    }
}
