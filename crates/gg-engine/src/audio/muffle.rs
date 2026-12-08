//! Muffles a bus, as a pause menu does what plays behind it.
//!
//! It's an effect of the engine's own, because kira's filter colors the sound between its ends: it
//! mixes by powers, so a sound and its filtered copy, nearly alike, sum 3 dB too loud halfway.

use std::f32::consts::{FRAC_1_SQRT_2, PI};

use gg_core::math::libm::{exp2f, log2f, tanf};
use kira::effect::Effect;
use kira::info::Info;
use kira::modulator::ModulatorId;
use kira::{Easing, Frame, Mapping, Parameter, Value};

/// The low-pass filter's frequency fully muffled, in Hz: a voice or a melody keeps its body and
/// loses its edge.
const MUFFLED_HZ: f32 = 600.0;

/// The low-pass filter's frequency as it starts to muffle, in Hz: beyond hearing.
const OPEN_HZ: f32 = 20_000.0;

/// The level fully muffled, as an amplitude: -3 dB.
const MUFFLED_LEVEL: f32 = FRAC_1_SQRT_2;

/// The amount by which only what's filtered is heard. Below it, the bus fades over from the sound
/// as it was, with the filter still above 16 kHz, where the two differ in little.
const FILTERED: f32 = 0.05;

/// Below this amplitude, -300 dB, the filter's state is taken as 0. Otherwise it would fall for
/// ever in subnormal numbers, which some processors add slowly.
const NOTHING: f32 = 1e-15;

/// A bus's muffling, from 0, which passes every frame through as it is, to 1.
///
/// Its low-pass filter falls 12 dB an octave and has no resonance. It closes evenly in octaves.
pub(super) struct Muffle {
    amount: Parameter,
    /// The filter's two states, as `synth`'s.
    states: [Frame; 2],
}

impl Muffle {
    /// Muffles by the value of `modulator`, which is now `amount`.
    pub(super) fn new(modulator: impl Into<ModulatorId>, amount: f32) -> Self {
        let same = Mapping {
            input_range: (0.0, 1.0),
            output_range: (0.0, 1.0),
            easing: Easing::Linear,
        };
        let value = Value::from_modulator(modulator, same);
        Self {
            amount: Parameter::new(value, f64::from(amount)),
            states: [Frame::ZERO; 2],
        }
    }
}

impl Effect for Muffle {
    fn process(&mut self, frames: &mut [Frame], dt: f64, info: &Info) {
        self.amount.update(dt * frames.len() as f64, info);
        let steady = self.amount.previous_value() == self.amount.value();
        if steady && self.amount.value() == 0.0 {
            self.states = [Frame::ZERO; 2];
            return;
        }
        let count = frames.len() as f64;
        let mut filter = LowPass::new(self.amount.value() as f32, dt as f32);
        for (at, frame) in frames.iter_mut().enumerate() {
            if !steady {
                let amount = self.amount.interpolated_value((at + 1) as f64 / count);
                filter = LowPass::new(amount as f32, dt as f32);
            }
            *frame = filter.muffled(*frame, &mut self.states);
        }
        for state in &mut self.states {
            for side in [&mut state.left, &mut state.right] {
                // A frame that isn't a number, as a WAV can hold, would stay in it.
                if side.abs() < NOTHING || !side.is_finite() {
                    *side = 0.0;
                }
            }
        }
    }
}

/// The filter at one amount: a state-variable low-pass, by Andrew Simper's trapezoidal integration,
/// which stays stable while its frequency moves.
#[derive(Clone, Copy)]
struct LowPass {
    a1: f32,
    a2: f32,
    a3: f32,
    /// Amplitudes of the sound as it was and as filtered.
    dry: f32,
    wet: f32,
}

impl LowPass {
    /// Muffling by `amount`, for frames `dt` seconds apart.
    fn new(amount: f32, dt: f32) -> Self {
        let hz = OPEN_HZ * exp2f(log2f(MUFFLED_HZ / OPEN_HZ) * amount);
        let g = tanf(PI * (hz * dt).min(0.49));
        let a1 = 1.0 / (1.0 + g * (g + std::f32::consts::SQRT_2));
        let a2 = g * a1;
        let filtered = (amount / FILTERED).min(1.0);
        let level = 1.0 + (MUFFLED_LEVEL - 1.0) * amount;
        Self {
            a1,
            a2,
            a3: g * a2,
            dry: (1.0 - filtered) * level,
            wet: filtered * level,
        }
    }

    fn muffled(&self, frame: Frame, states: &mut [Frame; 2]) -> Frame {
        let [ic1, ic2] = *states;
        let v3 = frame - ic2;
        let v1 = ic1 * self.a1 + v3 * self.a2;
        let v2 = ic2 + ic1 * self.a2 + v3 * self.a3;
        *states = [v1 * 2.0 - ic1, v2 * 2.0 - ic2];
        frame * self.dry + v2 * self.wet
    }
}
