//! A sampled step owns its remaining ticks and any controls it pressed.

use gg_api::{Failure, InputEvent, Observe};

use super::connection::Reply;
use super::observe::Sampler;
use super::parse::{self, Call, bad_params};
use super::{Api, actions, hand, is_release_or_unfocus, still_down};
use crate::layer::Stack;
use crate::main_loop::Stepper;
use crate::{Context, World, codes};

/// Travels with the world. Only the main thread hands events or answers the caller.
pub(crate) struct Trial {
    sampler: Sampler,
    releases: Vec<InputEvent>,
    revisions: u64,
    reply: Reply,
    finished: Result<bool, Failure>,
}

impl Trial {
    /// Stop this batch immediately on an edge or an error, counting the tick just completed.
    pub(crate) fn sample(&mut self, world: &World, ticks: u64) -> bool {
        self.finished = self.sampler.sample(world, ticks);
        !matches!(self.finished, Ok(false))
    }
}

/// Reads may interleave. Yield to a change before it affects a sample or inherits unrun steps.
pub(super) fn interrupts(call: &Call) -> bool {
    matches!(
        call,
        Call::Resume
            | Call::Stop
            | Call::Step(_)
            | Call::Scene(_)
            | Call::Quit
            | Call::Input(..)
            | Call::Press { .. }
            | Call::Patch(..)
            | Call::SavePrefab { .. }
            | Call::Snapshot { .. }
    )
}

impl Api {
    pub(super) fn start_trial(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &Stepper,
        events: Option<Vec<InputEvent>>,
        observe: Observe,
    ) -> Result<impl FnOnce(Reply) -> Trial + use<>, Failure> {
        let method = if events.is_some() { "input" } else { "step" };
        if !stepper.paused() || stack.is_peer() || cx.world_held() {
            return Err(bad_params(
                method,
                "needs paused local play outside a menu to observe",
            ));
        }
        if stack.trial().is_some() || stepper.steps() != 0 || !self.holds.is_empty() {
            return Err(bad_params(
                method,
                "can't observe during another step or hold",
            ));
        }
        let sampler = Sampler::start(cx.world(), observe, stepper.ticks)?;
        self.down.retain(|release| still_down(cx, release));
        let presses = presses(cx, stack, &self.down, events.unwrap_or_default())?;
        let releases = parse::releases(&presses);
        hand(cx, stack, &presses, &mut Vec::new(), None).expect("checked presses never aim");
        self.down.extend_from_slice(&releases);
        let revisions = cx.dev.revisions;
        Ok(move |reply| Trial {
            sampler,
            releases,
            revisions,
            reply,
            finished: Ok(false),
        })
    }

    pub(super) fn finish_trial(
        &mut self,
        cx: &mut Context,
        stack: &mut Stack,
        stepper: &mut Stepper,
        interruption: Option<&str>,
    ) {
        let peer = stack.is_peer();
        let Some(trial) = stack.trial() else { return };
        let interrupted = interruption.or_else(|| {
            if trial.revisions != cx.dev.revisions {
                Some("a file reload or edit interrupted sampling")
            } else if cx.world_held() || peer {
                Some("the game left local play or held the world")
            } else {
                None
            }
        });
        if interrupted.is_none() && stepper.steps() != 0 && matches!(trial.finished, Ok(false)) {
            return;
        }
        let trial = stack.trial().take().expect("still sampling");
        stepper.finish_steps();
        hand(cx, stack, &trial.releases, &mut Vec::new(), None).expect("releases never aim");
        parse::hold(&mut self.down, &trial.releases);
        match (trial.finished, interrupted) {
            (Err(error), _) => trial.reply.send(Err(error)),
            (_, Some(why)) => trial.reply.send(Err(Failure::new(
                codes::API_OBSERVATION_CHANGED,
                format!("{why} at tick {}. Earlier ticks still ran", stepper.ticks),
            ))),
            _ => trial.reply.result(&trial.sampler.finish()),
        }
    }
}

/// Resolve every binding before handing anything. An action normally releases its other bindings.
/// Refuse a held binding instead, so a trial can't release another caller's press.
fn presses(
    cx: &Context,
    stack: &Stack,
    down: &[InputEvent],
    events: Vec<InputEvent>,
) -> Result<Vec<InputEvent>, Failure> {
    let mut presses = Vec::new();
    let invalid = || {
        bad_params(
            "input",
            "takes only presses or actions that press controls with `observe`",
        )
    };
    for event in events {
        let at = presses.len();
        match event {
            InputEvent::Action { name, value } => {
                presses.extend(actions::events(cx, stack, &name, value)?);
            }
            InputEvent::Key {
                pressed: true,
                repeat: false,
                ..
            }
            | InputEvent::Button { pressed: true, .. }
            | InputEvent::PadButton { pressed: true, .. }
            | InputEvent::PadTrigger { .. }
            | InputEvent::PadStick { .. } => presses.push(event),
            _ => return Err(invalid()),
        }
        let made = &presses[at..];
        let acquired = parse::releases(made);
        if acquired.is_empty() {
            return Err(invalid());
        }
        for release in acquired
            .iter()
            .chain(made.iter().filter(|event| is_release_or_unfocus(event)))
        {
            if down.contains(release)
                || matches!(release, InputEvent::Key { .. } | InputEvent::Button { .. })
                    && still_down(cx, release)
            {
                return Err(bad_params(
                    "input",
                    format!("can't observe while {} is held", parse::held_name(release)),
                ));
            }
        }
    }
    presses.retain(|event| !is_release_or_unfocus(event));
    Ok(presses)
}
