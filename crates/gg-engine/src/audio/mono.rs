//! Mono: both sides of the mix played alike, for a player who hears with one ear.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kira::Frame;
use kira::effect::Effect;
use kira::info::Info;

/// How long it takes to come and go, in seconds, so that a change doesn't click.
const FADE: f32 = 0.05;

/// The main bus as mono while `on` says so. Otherwise every frame passes through as it is.
pub(super) struct Mono {
    on: Arc<AtomicBool>,
    /// How far both sides are the same, 0 to 1.
    amount: f32,
}

impl Mono {
    pub(super) fn new(on: Arc<AtomicBool>) -> Self {
        let amount = f32::from(u8::from(on.load(Ordering::Relaxed)));
        Self { on, amount }
    }
}

impl Effect for Mono {
    fn process(&mut self, frames: &mut [Frame], dt: f64, _: &Info) {
        let on = self.on.load(Ordering::Relaxed);
        if !on && self.amount == 0.0 {
            return;
        }
        let step = if on { dt as f32 } else { -dt as f32 } / FADE;
        for frame in frames {
            self.amount = (self.amount + step).clamp(0.0, 1.0);
            let both = (frame.left + frame.right) / 2.0;
            frame.left += (both - frame.left) * self.amount;
            frame.right += (both - frame.right) * self.amount;
        }
    }
}
