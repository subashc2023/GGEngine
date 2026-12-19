//! A pipeline made again for each format of target it draws into.
//!
//! A window's output changes format as it goes between SDR and HDR, and other windows have their
//! own.

use std::sync::Arc;

use gg_core::Result;
use gg_gpu::{Device, Format, GraphicsDesc, Pipeline};

/// One pipeline per format of target, each made before the first frame that draws into one.
pub(crate) struct Pipelines {
    device: Arc<Device>,
    /// What each is made from, for the format it's given.
    desc: fn(Format) -> GraphicsDesc<'static>,
    made: Vec<(Format, Pipeline)>,
}

impl Pipelines {
    /// No pipelines yet, of what `desc` gives for a format.
    pub(crate) fn new(device: &Arc<Device>, desc: fn(Format) -> GraphicsDesc<'static>) -> Self {
        Self {
            device: device.clone(),
            desc,
            made: Vec::new(),
        }
    }

    /// Whether a pipeline for a target of `format` has been made.
    pub(crate) fn has(&self, format: Format) -> bool {
        self.made.iter().any(|&(made_for, _)| made_for == format)
    }

    /// Makes a pipeline for a target of `format` without mutating `self`, so it can run inside a
    /// worker thread. Install it with [`insert`](Self::insert).
    pub(crate) fn make(&self, format: Format) -> Result<Pipeline> {
        Pipeline::graphics(&self.device, &(self.desc)(format))
    }

    /// Installs a pipeline made by [`make`](Self::make) for `format`.
    pub(crate) fn insert(&mut self, format: Format, pipeline: Pipeline) {
        debug_assert!(!self.has(format), "duplicate pipeline for {format:?}");
        self.made.push((format, pipeline));
    }

    /// Makes the pipeline for a target of `format`, unless it's made. Must precede the frame that
    /// draws with it.
    pub(crate) fn prepare(&mut self, format: Format) -> Result<()> {
        if !self.has(format) {
            let pipeline = self.make(format)?;
            self.made.push((format, pipeline));
        }
        Ok(())
    }

    /// The pipeline for a target of `format`.
    ///
    /// # Panics
    ///
    /// - If none was [prepared](Self::prepare).
    pub(crate) fn of(&self, format: Format) -> &Pipeline {
        (self.made.iter())
            .find(|&&(made_for, _)| made_for == format)
            .map(|(_, pipeline)| pipeline)
            .expect("a pipeline for each format of target")
    }

    /// How many it has made.
    #[cfg(feature = "egui")]
    pub(crate) fn len(&self) -> usize {
        self.made.len()
    }
}
