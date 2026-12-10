//! Vulkan, loaded on a thread of its own while the rest of a run starts.

use std::panic;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use gg_core::{Error, Result};
use gg_gpu::{Instance, InstanceDesc};

use crate::codes;

/// Vulkan's loader, drivers and instance, which a thread loads for a [`Renderer`] to start on.
///
/// Loading the drivers takes most of a renderer's start: 90 to 150 ms on an M5 Max. It needs no
/// window, so a run starts it first and opens its window meanwhile.
///
/// A failure comes out as the renderer starts. Dropped unused, it waits for the thread, because a
/// process can't safely exit while its drivers load.
///
/// [`Renderer`]: crate::Renderer
pub struct Vulkan(Option<Result<JoinHandle<Result<Arc<Instance>>>>>);

impl Vulkan {
    /// Starts loading Vulkan for app `app_name`, whose name GPU tools such as RenderDoc show.
    ///
    /// It runs under Vulkan validation if `validation`. A renderer with a window needs `windows`.
    pub fn load(app_name: &str, validation: bool, windows: bool) -> Self {
        let app_name = app_name.to_owned();
        let loading = thread::Builder::new()
            // Within the 15 bytes Linux keeps of a thread's name.
            .name("gg-vulkan".to_owned())
            .spawn(move || {
                Instance::new(&InstanceDesc {
                    app_name: &app_name,
                    validation,
                    windows,
                })
            })
            .map_err(|error| {
                Error::new(
                    codes::RENDERER_THREADS,
                    "can't start a thread to load Vulkan",
                )
                .with_source(error)
            });
        Self(Some(loading))
    }

    /// The instance, once made. A panic making it resumes here.
    ///
    /// # Errors
    ///
    /// - Making it failed: [`Instance::new`]'s error.
    /// - `renderer.threads`: the thread didn't start.
    pub(crate) fn loaded(mut self) -> Result<Arc<Instance>> {
        let _zone = gg_core::zone!("wait for Vulkan");
        let loading = self.0.take().expect("taken only here and as it drops");
        match loading?.join() {
            Ok(instance) => instance,
            Err(panic) => panic::resume_unwind(panic),
        }
    }
}

impl Drop for Vulkan {
    fn drop(&mut self) {
        if let Some(Ok(loading)) = self.0.take() {
            // The run is ending for another reason, which it reports in place of this one's.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the run is ending for another reason, which it reports"
            )]
            let _ = loading.join();
        }
    }
}
