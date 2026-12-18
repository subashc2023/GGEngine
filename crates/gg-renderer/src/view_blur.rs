//! The view out of focus, as a menu shows it behind itself
//! ([`RenderData::view_blur`](crate::RenderData::view_blur)).
//!
//! It goes down and up bloom's chain between passes of its own (`shaders/view_blur.slang`), as far
//! as its width asks. Bloom keeps some of every level, which glows. This keeps only the deepest.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::{Result, label};
use gg_gpu::{ComputePipeline, Device, Frame, Graph, ImageId, PassId};

use crate::bloom::{BloomPass, Chain, ChainNames, GROUP, MOST};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/view_blur.spv"));

/// The blurred colors' name in a frame's graph.
pub(crate) const DEFOCUSED: &str = "view defocused";

/// The blur's standard deviation at 1, as a share of the view's shorter side: 27 pixels at 1080.
const WIDEST: f32 = 0.025;

/// The variance of going down `levels` of the chain and up again, in square pixels.
///
/// - Each downsample's 13 taps have a variance of 1.75, in the texels they read. Each upsample's
///   tent has 0.6875, in the level's own. Level k's texels span 2^k pixels, and variances add up,
///   to 1.5 × (4^k − 1).
/// - The first downsample has 1 less, and the last upsample 0.25 of the first level's texels, which
///   are 4 square pixels each.
fn through(levels: usize) -> f32 {
    match levels {
        0 => 0.0,
        _ => 1.5 * ((1_u64 << (2 * levels)) as f32 - 1.0) - 2.0,
    }
}

/// How deep a blur goes into the chain, and how much of the deepest level it takes.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reach {
    levels: usize,
    /// The deepest level's share over the one above it, or over the view.
    deepest: f32,
}

/// Whether a view blurs by `blur`: only above 0.
pub(crate) fn blurs(blur: f32) -> bool {
    blur > 0.0
}

impl Reach {
    /// The reach of `blur`, 0 to 1, for a view of `size` pixels. `None` for no blur.
    ///
    /// The variance is the blur's exactly, between a level and the next too, so the blur widens
    /// evenly.
    fn new(blur: f32, size: [u32; 2]) -> Option<Self> {
        let shorter = size[0].min(size[1]) as f32;
        if !blurs(blur) {
            return None;
        }
        let deviation = blur.min(1.0) * WIDEST * shorter;
        let variance = deviation * deviation;
        // The levels whole that have less than the variance, and the next in part.
        let whole = (1..MOST).take_while(|&levels| variance > through(levels));
        let above = whole.count();
        let [least, most] = [above, above + 1].map(through);
        Some(Self {
            levels: above + 1,
            deepest: ((variance - least) / (most - least)).min(1.0),
        })
    }

    /// What the upsample onto the `above`th image takes of the level below it: the view is 0, and
    /// the first level 1.
    fn share(self, above: usize) -> f32 {
        if above + 1 == self.levels {
            self.deepest
        } else {
            1.0
        }
    }
}

/// `Push` in `shaders/view_blur.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct BlurPush {
    size: [u32; 2],
    source_size: [u32; 2],
    view: u32,
    level: u32,
    target: u32,
    share: f32,
}

const _: () = {
    assert!(size_of::<BlurPush>() <= 128);
    assert!(size_of::<BlurPush>() == 32);
    assert!(offset_of!(BlurPush, size) == 0);
    assert!(offset_of!(BlurPush, source_size) == 8);
    assert!(offset_of!(BlurPush, view) == 16);
    assert!(offset_of!(BlurPush, level) == 20);
    assert!(offset_of!(BlurPush, target) == 24);
    assert!(offset_of!(BlurPush, share) == 28);
};

pub(crate) struct ViewBlurPass {
    first: ComputePipeline,
    last: ComputePipeline,
}

/// A frame's blur in its graph: the chain from the view's colors, and the pass into `blurred`,
/// which the view shows.
pub(crate) struct Plan {
    reach: Reach,
    chain: Chain,
    last: PassId,
    blurred: ImageId,
}

impl Plan {
    pub(crate) fn blurred(&self) -> ImageId {
        self.blurred
    }
}

impl ViewBlurPass {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        Ok(Self {
            first: pipeline("view blur first", c"first_main")?,
            last: pipeline("view blur", c"last_main")?,
        })
    }

    /// Declares in `graph` the view's `colors`, `size` pixels, blurred by `blur` into colors of the
    /// graph's own. `None` for no blur, which declares nothing.
    pub(crate) fn plan(
        graph: &mut Graph,
        blur: f32,
        colors: ImageId,
        size: [u32; 2],
    ) -> Option<Plan> {
        let reach = Reach::new(blur, size)?;
        let names = ChainNames {
            images: [
                "view blur 1",
                "view blur 2",
                "view blur 3",
                "view blur 4",
                "view blur 5",
                "view blur 6",
                "view blur 7",
                "view blur 8",
            ],
            downs: [
                label!("view blur down 1"),
                label!("view blur down 2"),
                label!("view blur down 3"),
                label!("view blur down 4"),
                label!("view blur down 5"),
                label!("view blur down 6"),
                label!("view blur down 7"),
                label!("view blur down 8"),
            ],
            ups: [
                label!("view blur up 1"),
                label!("view blur up 2"),
                label!("view blur up 3"),
                label!("view blur up 4"),
                label!("view blur up 5"),
                label!("view blur up 6"),
                label!("view blur up 7"),
            ],
        };
        let chain = Chain::plan(graph, &names, colors, size, reach.levels);
        let (first, _) = chain.first().expect("a blur reaches a level");
        let blurred = graph.hdr(DEFOCUSED, size);
        let last = (graph.compute(label!("view blur")))
            .sample(colors)
            .sample(first)
            .overwrite(blurred)
            .add();
        Some(Plan {
            reach,
            chain,
            last,
            blurred,
        })
    }

    /// Records `plan`, through `bloom`'s chain.
    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &Plan, bloom: &BloomPass) {
        let (view, size) = plan.chain.source();
        let (level, level_size) = plan.chain.first().expect("a blur reaches a level");
        let mut pass = frame.compute(plan.chain.first_pass());
        let push = BlurPush {
            size: level_size,
            source_size: size,
            view: pass.sampled(view),
            level: 0,
            target: pass.storage(level, 0),
            share: 0.0,
        };
        pass.set_pipeline(&self.first);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([
            level_size[0].div_ceil(GROUP),
            level_size[1].div_ceil(GROUP),
            1,
        ]);
        drop(pass);
        bloom.record_chain(frame, &plan.chain, |above| plan.reach.share(above));
        let mut pass = frame.compute(plan.last);
        let push = BlurPush {
            size,
            source_size: level_size,
            view: pass.sampled(view),
            level: pass.sampled(level),
            target: pass.storage(plan.blurred, 0),
            share: plan.reach.share(0),
        };
        pass.set_pipeline(&self.last);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The blur's standard deviation, in pixels, by the levels it takes.
    fn deviation(reach: Reach) -> f32 {
        let (above, deepest) = (through(reach.levels - 1), through(reach.levels));
        (above + reach.deepest * (deepest - above)).sqrt()
    }

    /// The blur widens in proportion to what's asked, level after level, the same share of any
    /// view. None, or NaN, blurs nothing.
    #[test]
    fn the_blur_widens_evenly_from_none() {
        for size in [[1280, 720], [3840, 2160], [1080, 1920], [40, 30]] {
            for blur in [0.0, -1.0, f32::NAN] {
                assert_eq!(Reach::new(blur, size), None, "{blur} of {size:?}");
            }
            for step in 1..=100 {
                let blur = step as f32 / 100.0;
                let reach = Reach::new(blur, size).expect("a blur");
                let want = blur * WIDEST * size[0].min(size[1]) as f32;
                let got = deviation(reach);
                assert!(
                    (got - want).abs() <= 1e-3 * want + 1e-3,
                    "{blur} of {size:?} blurs by {got} pixels, not {want}: {reach:?}"
                );
                assert!((0.0..=1.0).contains(&reach.deepest), "{reach:?}");
            }
            assert_eq!(Reach::new(7.0, size), Reach::new(1.0, size));
        }
        // 27 pixels at 1080, between the fourth level's 19.6 and the fifth's 39.2.
        let reach = Reach::new(1.0, [1920, 1080]).expect("a blur");
        assert_eq!(reach.levels, 5);
        // Past the chain's deepest level, it stays there.
        let widest = Reach::new(1.0, [1 << 20, 1 << 20]).expect("a blur");
        assert_eq!((widest.levels, widest.deepest), (MOST, 1.0));
    }
}
