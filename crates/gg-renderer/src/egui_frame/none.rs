//! A build without `egui`: no UI to draw. [`EguiFrame`] has no values, so what takes one never
//! runs.

use std::convert::Infallible;
use std::marker::PhantomData;
use std::sync::Arc;

use gg_core::Result;
use gg_gpu::{Device, Format, Frame, Pass};

use crate::display::OutputLight;
use crate::view::View;

pub(crate) struct EguiFrame<'a>(Infallible, PhantomData<&'a ()>);

impl EguiFrame<'_> {
    pub(crate) fn draws_view(&self) -> bool {
        match self.0 {}
    }
}

pub(crate) struct UiPass;

impl UiPass {
    pub(crate) fn new(_: &Arc<Device>) -> Self {
        Self
    }

    pub(crate) fn prepare(&mut self, _: Format, ui: &EguiFrame<'_>) -> Result<()> {
        match ui.0 {}
    }

    pub(crate) fn queue(&mut self, ui: &mut EguiFrame<'_>) {
        match ui.0 {}
    }

    pub(crate) fn write_textures(&mut self, _: &mut Frame<'_>) -> Result<()> {
        Ok(())
    }

    pub(crate) fn draw(
        &self,
        _: &mut Pass<'_, '_>,
        ui: &EguiFrame<'_>,
        _: OutputLight,
        _: Option<&View<'_>>,
    ) -> Result<()> {
        match ui.0 {}
    }

    pub(crate) fn free_textures(&mut self) {}
}
