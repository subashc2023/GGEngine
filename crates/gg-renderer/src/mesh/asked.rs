//! Pipelines that frames ask for and don't wait for, because another shader stands in.
//!
//! A model's shader takes a Mac's driver a second or two to compile, a freeze where play is what
//! shows its kind of material first. So a frame that lacks its pipelines draws the material by a
//! shader like it ([`MeshPass::stand_ins`]), of the same color, textures and cutout, and a thread
//! makes each of them meanwhile. The first frame after that draws with it, as if the material had
//! changed. Only the engine's model shaders have stand-ins, and those are never recompiled or
//! removed, so what a thread makes always fits its shader.
//!
//! The frame that asks first waits a moment
//! ([`Settings::stand_in_after`](crate::Settings::stand_in_after)), so that no stand-in flashes by
//! where `gg-ahead` made the pipelines: the pipeline cache gives those in microseconds. What comes
//! later is installed only as a frame starts, which then draws the view anew.
//!
//! [`Streaming::pipelines`](crate::Streaming::pipelines) counts what's asked for, so a capture
//! waits for the material itself.

use std::panic;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gg_core::Result;
use gg_gpu::Pipeline;
use tracing::debug;

use super::cull::Bounds;
use super::pipelines::{Variant, make_variant};
use super::{GpuShader, MeshPass, visibility};

/// What a frame asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// A shader's variant, by the shader's index.
    Variant(usize, Variant),
    /// The visibility buffer's shading and normals of what has layers.
    Layers,
}

/// What a thread made of an [`Ask`].
enum Made {
    Variant(usize, Variant, Pipeline),
    Layers(visibility::Layered),
}

/// A thread at work on an [`Ask`].
struct Making {
    ask: Ask,
    asked: Instant,
    /// Whether the frame that asked is still being prepared, so no frame has drawn without it.
    new: bool,
    thread: JoinHandle<Result<Made>>,
}

/// The pipelines asked for, and the threads that make them.
#[derive(Default)]
pub(super) struct Asked {
    making: Vec<Making>,
    /// What couldn't be made. A frame that needs it makes it and waits, so it fails as it would
    /// have.
    refused: Vec<Ask>,
}

impl Asked {
    /// Has a thread make what `ask` names by `make`, unless one does. Whether it's on its way: not
    /// if it was refused, or no thread starts.
    fn ask(&mut self, ask: Ask, make: impl FnOnce() -> Result<Made> + Send + 'static) -> bool {
        if self.refused.contains(&ask) {
            return false;
        }
        if self.makes(ask) {
            return true;
        }
        let thread = thread::Builder::new().name("gg-pipelines".to_owned());
        match thread.spawn(make) {
            Ok(thread) => {
                self.making.push(Making {
                    ask,
                    asked: Instant::now(),
                    new: true,
                    thread,
                });
                true
            }
            Err(error) => {
                debug!(%error, "No thread makes a pipeline beside the frames");
                false
            }
        }
    }

    /// Whether a thread makes what `ask` names, or has and it isn't taken yet.
    fn makes(&self, ask: Ask) -> bool {
        self.making.iter().any(|making| making.ask == ask)
    }

    /// Waits for what's being made, until something has taken `most`: the driver compiles it, so it
    /// has others to compile too.
    fn wait(&self, most: Duration) {
        let waits = |making: &Making| {
            (!making.thread.is_finished()).then(|| most.saturating_sub(making.asked.elapsed()))
        };
        while let Some(left) = self.making.iter().filter_map(waits).min()
            && !left.is_zero()
        {
            thread::sleep(left.min(Duration::from_micros(200)));
        }
    }

    /// Takes something that `of` picks and a thread has made, if any has, and refuses what one
    /// couldn't.
    fn made(&mut self, of: fn(&Making) -> bool) -> Option<Made> {
        loop {
            let finished = |making: &Making| of(making) && making.thread.is_finished();
            let at = self.making.iter().position(finished)?;
            let Making { ask, thread, .. } = self.making.swap_remove(at);
            match thread.join() {
                Ok(Ok(made)) => return Some(made),
                Ok(Err(error)) => {
                    debug!(%error, ?ask, "A pipeline asked for can't be made");
                    self.refused.push(ask);
                }
                Err(panic) => panic::resume_unwind(panic),
            }
        }
    }
}

impl Drop for Asked {
    /// Waits for what's being made, because the driver may be making it as the process ends.
    fn drop(&mut self) {
        for Making { thread, .. } in self.making.drain(..) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "nothing draws with it, and a panic there has been logged"
            )]
            let _ = thread.join();
        }
    }
}

impl MeshPass {
    /// How many pipelines frames asked for and draw without.
    pub(crate) fn asked(&self) -> usize {
        self.asked.making.len()
    }

    /// Installs the pipelines that earlier frames asked for and that are made. Returns whether any
    /// was, which changes what's drawn.
    pub(crate) fn install_asked(&mut self) -> bool {
        for making in &mut self.asked.making {
            making.new = false;
        }
        self.install(|_| true)
    }

    /// Waits `most` for what the frame asked for, and installs what's made of what `of` picks.
    ///
    /// Leaves what earlier frames asked for: they drew without it, so the next frame has to know
    /// that the view changes ([`install_asked`](Self::install_asked)).
    fn install_at_once(&mut self, most: Duration, of: fn(&Making) -> bool) {
        if !most.is_zero() {
            self.asked.wait(most);
            self.install(of);
        }
    }

    /// Installs what's made of what `of` picks, and returns whether anything was.
    fn install(&mut self, of: fn(&Making) -> bool) -> bool {
        let mut installed = false;
        while let Some(made) = self.asked.made(of) {
            match made {
                Made::Variant(index, variant, pipeline) => {
                    self.install_variant(index, variant, pipeline);
                }
                Made::Layers(pipelines) => self.install_layered(pipelines),
            }
            installed = true;
        }
        installed
    }

    /// Has the visibility buffer's culling in `bounds` shade what has layers as if it had none,
    /// until the pipelines for it are made. Asks for them, and waits a moment.
    pub(crate) fn stand_in_for_layers(&mut self, bounds: &mut Bounds) {
        let Some(most) = self.stand_in_after else {
            return;
        };
        if !bounds.layered || self.layered.is_some() {
            return;
        }
        let device = self.device.clone();
        let make = move || Self::make_layered(&device).map(Made::Layers);
        self.asked.ask(Ask::Layers, make);
        self.install_at_once(most, |making| making.new && making.ask == Ask::Layers);
        bounds.layered = self.layered.is_some() || !self.asked.makes(Ask::Layers);
    }

    /// Asks for the `missing` variants that other shaders stand in for, and waits a moment. Leaves
    /// those the frame has to wait for: the rest, and what stands in where that's missing too.
    pub(crate) fn stand_in(&mut self, missing: &mut Vec<(usize, Variant)>) {
        let Some(most) = self.stand_in_after.filter(|_| !missing.is_empty()) else {
            return;
        };
        for &(index, variant) in &*missing {
            let shader = self.shaders[index].as_ref();
            let shader = shader.expect("missing variant refers to an active shader");
            if self.stand_ins(shader, variant).next().is_none() {
                continue;
            }
            let (device, source) = (self.device.clone(), shader.source.clone());
            let make = move || {
                let pipeline = make_variant(&device, &source, variant)?;
                Ok(Made::Variant(index, variant, pipeline))
            };
            self.asked.ask(Ask::Variant(index, variant), make);
        }
        // Not the layers': the frame is planned without them.
        self.install_at_once(most, |making| {
            making.new && matches!(making.ask, Ask::Variant(..))
        });
        missing.retain(|&(index, variant)| self.made(index, variant).is_none());
        let mut at = 0;
        while let Some(&(index, variant)) = missing.get(at) {
            let shader = self.shaders[index].as_ref();
            let shader = shader.expect("missing variant refers to an active shader");
            let made =
                (self.stand_ins(shader, variant)).any(|other| self.made(other, variant).is_some());
            let waited = self.stand_ins(shader, variant).last();
            match waited.filter(|_| self.asked.makes(Ask::Variant(index, variant))) {
                None => at += 1,
                Some(waited) if made || missing.contains(&(waited, variant)) => {
                    missing.swap_remove(at);
                }
                Some(waited) => {
                    missing[at] = (waited, variant);
                    at += 1;
                }
            }
        }
    }

    /// The shaders that draw `variant` in the place of `shader`, a model's, the nearest first:
    ///
    /// - For materials with layers, the shader for those without.
    /// - For masked materials, the opaque one, where `variant` shades only what's as near as the
    ///   depth drawn before it, which has their holes.
    fn stand_ins(&self, shader: &GpuShader, variant: Variant) -> impl Iterator<Item = usize> {
        let plain = |masked: bool| {
            let blend = shader.source.blend;
            self.shaders.iter().position(|other| {
                other.as_ref().is_some_and(|other| {
                    other.model
                        && !(other.layered || other.has_passing)
                        && (other.source.blend, other.has_shadow) == (blend, masked)
                })
            })
        };
        let unlayered = shader.layered.then(|| plain(shader.has_shadow));
        let unmasked = (shader.masked && variant.shades_nearest()).then(|| plain(false));
        [unlayered, unmasked].into_iter().flatten().flatten()
    }

    /// Shader `index`'s pipeline for `variant`, if it's made.
    fn made(&self, index: usize, variant: Variant) -> Option<&Pipeline> {
        self.shaders[index].as_ref()?.pipelines[variant as usize].as_ref()
    }

    /// The pipeline that draws `shader`'s `variant`: its own, or its stand-in's until that's made.
    ///
    /// # Panics
    ///
    /// - If neither was prepared before the frame began.
    pub(super) fn pipeline<'a>(&'a self, shader: &'a GpuShader, variant: Variant) -> &'a Pipeline {
        let own = shader.pipelines[variant as usize].as_ref();
        let stand_in = || {
            let mut stand_ins = self.stand_ins(shader, variant);
            stand_ins.find_map(|other| self.made(other, variant))
        };
        own.or_else(stand_in).unwrap_or_else(|| {
            panic!(
                "shader {:?} variant {variant:?} was not prepared before frame",
                shader.source.name
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use gg_core::Error;

    use super::*;
    use crate::codes;

    /// A frame waits no longer than its bound for what it asks for, and for what comes sooner only
    /// until it's there. What can't be made isn't asked for again, so the next frame that needs it
    /// makes it itself and fails as the driver did.
    #[test]
    fn a_frame_waits_a_moment_and_makes_what_a_thread_could_not() {
        let mut asked = Asked::default();
        let (compiles, driver) = mpsc::channel::<()>();
        let fails = || Err(Error::new(codes::RENDERER_THREADS, "no"));
        let compiled = move || {
            driver.recv().expect_err("the driver is done");
            fails()
        };
        assert!(asked.ask(Ask::Layers, compiled), "on its way");
        assert!(asked.ask(Ask::Layers, fails), "still on its way");
        assert_eq!(asked.making.len(), 1, "one thread makes it");
        asked.wait(Duration::from_millis(1));
        assert!(asked.made(|_| true).is_none(), "nothing to draw with yet");
        assert!(asked.makes(Ask::Layers), "past the bound");
        drop(compiles);
        asked.wait(Duration::from_secs(60));
        assert!(asked.made(|_| true).is_none(), "nothing to draw with");
        assert!(!asked.makes(Ask::Layers), "within the bound");
        assert!(!asked.ask(Ask::Layers, fails), "the frame makes it");
    }
}
