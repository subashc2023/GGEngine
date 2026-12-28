//! Makes the pipelines that play could need next, before a frame needs them.
//!
//! A frame waits for the pipelines it lacks, unless another shader stands in
//! ([`crate::Settings::stand_in_after`]). A driver compiles one in a tenth of a second to a
//! second: a freeze, the first time a kind of thing shows in play. So once a scene has loaded, a
//! thread makes them through the device's pipeline cache, and drops them. A frame that then needs
//! one has it from the cache at once, and the driver holds only the pipelines that draw.
//!
//! The cache's file keeps them, so a game's first run on a machine compiles them, and later runs
//! find them. A renderer without a cache makes nothing ahead, because nothing would hold it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use gg_core::Result;
use gg_gpu::Device;
use tracing::debug;

use crate::behind::BehindPass;
use crate::bloom::BloomPass;
use crate::cluster::Lighting;
use crate::depth_of_field::DepthOfFieldPass;
use crate::exposure::ExposurePass;
use crate::fog::FogPass;
use crate::lens::LensPass;
use crate::mesh::{MeshPass, likely_variants, make_variant};
use crate::motion_blur::MotionBlurPass;
use crate::particles::{Missing, ParticlePass};
use crate::shader::{self, Added};
use crate::skin::Skinning;
use crate::view_blur::ViewBlurPass;

/// The frames in a row that load nothing before pipelines are made ahead, so that they don't
/// compile beside those a load waits for.
const QUIET: u32 = 30;

/// How the view draws, by which pipelines are picked.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Drawing {
    /// Whether model shaders scale their derivatives, as an upscaled view's do.
    pub(crate) biased: bool,
    /// Whether meshlets go into a visibility buffer.
    pub(crate) visibility: bool,
    /// Whether opaque depth draws before the shading, for ambient occlusion or reflections.
    pub(crate) early: bool,
    /// Whether what draws by indices would shade where that depth is nearest: models, then shaders
    /// without normals to draw early. Beside a visibility buffer, one draw of the latter keeps the
    /// depth of all that draws by indices apart, so that none does.
    pub(crate) depth_shared: [bool; 2],
}

/// Starts the thread, and ends it with the renderer.
#[derive(Default)]
pub(crate) struct Ahead {
    /// The frames in a row that loaded nothing.
    quiet: u32,
    /// How many shaders and materials the meshes' pass had been given as this last looked for some
    /// to make pipelines of. A level that loads brings more.
    looked: [usize; 2],
    /// The shaders whose pipelines were made ahead, by index.
    shaders: Vec<u32>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Ahead {
    /// Notes a frame that drew the view as `drawing` says, and starts the thread if it has work.
    /// `loads` is whether the frame loaded anything, or its light settled.
    pub(crate) fn drew(
        &mut self,
        device: &Arc<Device>,
        meshes: &MeshPass,
        drawing: Drawing,
        loads: bool,
    ) {
        self.quiet = if loads {
            0
        } else {
            self.quiet.saturating_add(1)
        };
        let given = meshes.shaders_and_materials_given();
        if self.quiet < QUIET
            || self.looked == given
            || self.makes()
            || !device.has_pipeline_cache()
        {
            return;
        }
        self.looked = given;
        let mut shaders = meshes.shaders_in_use();
        shaders.retain(|shader| !self.shaders.contains(&shader.index));
        if shaders.is_empty() && !self.shaders.is_empty() {
            return;
        }
        self.shaders
            .extend(shaders.iter().map(|shader| shader.index));
        let (device, stop) = (device.clone(), self.stop.clone());
        self.thread = (thread::Builder::new().name("gg-ahead".to_owned()))
            .spawn(move || make(&device, shaders, drawing, &stop))
            .inspect_err(|error| debug!(%error, "No thread makes pipelines ahead"))
            .ok();
    }

    /// Whether the thread is at work.
    pub(crate) fn makes(&self) -> bool {
        (self.thread.as_ref()).is_some_and(|thread| !thread.is_finished())
    }
}

impl Drop for Ahead {
    /// Waits for the pipeline being made, because the driver may be making it as the process ends.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a panic there has been logged, and cost only what it would have made"
            )]
            let _ = thread.join();
        }
    }
}

/// Makes what a view drawn as `drawing` says could need, of the engine's flat shaders, of
/// `shaders`, and of the passes that these or an environment switch on, until `stop`.
///
/// What a pass that only a change of scene brings needs, such as bounce light's, isn't made: a
/// scene loads behind a curtain.
fn make(device: &Arc<Device>, shaders: Vec<Arc<Added>>, drawing: Drawing, stop: &AtomicBool) {
    let started = Instant::now();
    let mut made = 0_u32;
    // Goes on after a pipeline that can't be made: a frame that needs it says why.
    let mut each = |make: &dyn Fn() -> Result<()>| {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let began = Instant::now();
        made += u32::from(make().is_ok());
        // It rests as long as it worked, so frames keep the driver's compiler to themselves half
        // the time.
        thread::park_timeout(began.elapsed());
    };
    let any = |of: fn(&Added) -> bool| shaders.iter().any(|shader| of(shader));
    let (models, layered) = (any(|shader| shader.model), any(|shader| shader.layered));
    let glass = any(|shader| shader.passing.is_some());
    // The first hit's number or the first pickup needs a flat shader the game hasn't asked for yet.
    for shader in shader::flat().iter().chain(&shaders) {
        for variant in likely_variants(shader, device, drawing).iter() {
            each(&|| make_variant(device, shader, variant).map(drop));
        }
    }
    each(&|| ParticlePass::make(device, Missing::CORE).map(drop));
    each(&|| ParticlePass::make_distances(device).map(drop));
    each(&|| ViewBlurPass::new(device).map(drop));
    if glass {
        each(&|| BehindPass::new(device).map(drop));
        each(&|| BehindPass::make_down(device).map(drop));
    }
    if layered {
        each(&|| MeshPass::make_layered(device).map(drop));
    }
    if models {
        each(&|| ParticlePass::make(device, Missing::LIT).map(drop));
        each(&|| Lighting::make_pipeline(device).map(drop));
        each(&|| Skinning::make_pipeline(device).map(drop));
        each(&|| BloomPass::new(device).map(drop));
        each(&|| ExposurePass::new(device).map(drop));
        each(&|| LensPass::new(device).map(drop));
        each(&|| DepthOfFieldPass::make_coc(device).map(drop));
        each(&|| DepthOfFieldPass::make_blur(device).map(drop));
        each(&|| MotionBlurPass::make_pipelines(device).map(drop));
        each(&|| FogPass::make_fog(device).map(drop));
        each(&|| FogPass::make_volume(device).map(drop));
    }
    let ms = started.elapsed().as_millis() as u64;
    debug!(made, ms, "Pipelines made ahead");
}
