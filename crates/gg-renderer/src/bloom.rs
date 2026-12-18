//! Bloom: light spreading round what's bright, as through a lens.
//!
//! A chain downsamples the view's colors and upsamples back (`shaders/bloom.slang`). The last pass
//! blends the bloom in before the canvas, and grades as [`ColorGrading`] says. Where nothing
//! blooms, the last pass only grades.
//!
//! Where only the tonemapping reads the view after the bloom, the tonemapping blends the bloom in
//! as it reads the view ([`Late`]). The last pass would read and write the view whole for it.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::profile::Label;
use gg_core::{Result, label};
use gg_gpu::{ComputePipeline, Device, Frame, Graph, ImageId, PassId};

use crate::color_grading::{ColorGrading, ColorGradingData};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bloom.spv"));

/// Texels across and down per workgroup: `GROUP` in `shaders/bloom.slang` and
/// `shaders/view_blur.slang`.
pub(crate) const GROUP: u32 = 8;

/// The most levels: a view of 4,096 pixels or more on its shorter side blooms by this many.
pub(crate) const MOST: usize = 8;

/// How far each upsample lerps a level toward the one below.
///
/// The first level ends up 1 − s of itself, s(1 − s) of the second, and so on. The last takes the
/// rest: about a sixth at six levels. The result is wide, faint light, the way a lens spreads it.
const SHARE: f32 = 0.7;

/// Returns enough levels to halve the shorter side to 16 to 32 texels, up to [`MOST`].
///
/// So the last level spans the same share of any view. None under 32 pixels.
fn levels(size: [u32; 2]) -> usize {
    let shorter = size[0].min(size[1]);
    (shorter.max(1).ilog2() as usize)
        .saturating_sub(4)
        .min(MOST)
}

/// Whether a view `size` pixels blooms by `intensity`: only if `intensity` is above 0 and the view
/// has [`levels`].
pub(crate) fn blooms(intensity: f32, size: [u32; 2]) -> bool {
    intensity > 0.0 && levels(size) > 0
}

/// The sizes of the levels of a view of `size` pixels: each half the one before, rounded up.
fn sizes(size: [u32; 2]) -> impl Iterator<Item = [u32; 2]> {
    let half = |size: &[u32; 2]| Some(size.map(|side| side.div_ceil(2)));
    std::iter::successors(half(&size), half)
}

/// `Push` in `shaders/bloom.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct BloomPush {
    size: [u32; 2],
    source_size: [u32; 2],
    source: u32,
    target: u32,
    share: f32,
    /// Which of [`BLOOMS`](Self::BLOOMS) and [`GRADES`](Self::GRADES) the last pass does.
    does: u32,
    color_grading: ColorGradingData,
}

const _: () = {
    assert!(offset_of!(BloomPush, size) == 0);
    assert!(offset_of!(BloomPush, source_size) == 8);
    assert!(offset_of!(BloomPush, source) == 16);
    assert!(offset_of!(BloomPush, target) == 20);
    assert!(offset_of!(BloomPush, share) == 24);
    assert!(offset_of!(BloomPush, does) == 28);
    assert!(offset_of!(BloomPush, color_grading) == 32);
    assert!(size_of::<BloomPush>() == 128);
    assert!(size_of::<BloomPush>() <= 128);
};

impl BloomPush {
    const BLOOMS: u32 = 1;
    const GRADES: u32 = 2;
}

pub(crate) struct BloomPass {
    first: ComputePipeline,
    down: ComputePipeline,
    up: ComputePipeline,
    composite: ComputePipeline,
}

/// A frame's bloom and color grading in its graph. The chain has [`levels`] levels, or none if the
/// view doesn't bloom.
pub(crate) struct Plan {
    chain: Chain,
    /// The last pass, unless the tonemapping blends the bloom in ([`late`](Self::late)).
    composite: Option<PassId>,
    /// How far the view's colors go toward the first level.
    share: f32,
}

/// A bloom the tonemapping blends into the view as it reads it, in place of bloom's last pass:
/// `shaders/tent.slang`'s tent of the first level.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Late {
    /// The first level, which the pass that tonemaps samples, and its size.
    pub(crate) level: ImageId,
    pub(crate) size: [u32; 2],
    /// How far the view's colors go toward the level.
    pub(crate) share: f32,
}

impl Plan {
    /// The bloom its frame's tonemapping blends in, if it has no last pass of its own.
    pub(crate) fn late(&self) -> Option<Late> {
        let (level, size) = self.chain.first().filter(|_| self.composite.is_none())?;
        Some(Late {
            level,
            size,
            share: self.share,
        })
    }
}

/// Levels from an image's colors, `size` pixels, in a frame's graph: each downsampled from the one
/// before, then from the last up, each lerped toward the one below.
pub(crate) struct Chain {
    colors: ImageId,
    size: [u32; 2],
    levels: [Option<Level>; MOST],
}

/// The debug names of a chain's images, and its passes' labels.
pub(crate) struct ChainNames {
    pub(crate) images: [&'static str; MOST],
    pub(crate) downs: [Label; MOST],
    pub(crate) ups: [Label; MOST - 1],
}

/// A level: its image and the passes into it. The last has no upsample.
#[derive(Clone, Copy)]
struct Level {
    image: ImageId,
    size: [u32; 2],
    down: PassId,
    up: Option<PassId>,
}

impl Chain {
    /// Declares in `graph` a chain of `count` levels, at most [`MOST`], from `colors`, `size`
    /// pixels.
    pub(crate) fn plan(
        graph: &mut Graph,
        names: &ChainNames,
        colors: ImageId,
        size: [u32; 2],
        count: usize,
    ) -> Self {
        // Each level downsamples the one before; the first downsamples the colors.
        let mut levels = [None; MOST];
        let mut before = colors;
        for (i, size) in sizes(size).take(count).enumerate() {
            let image = graph.hdr(names.images[i], size);
            let down = graph.compute(names.downs[i]);
            let down = down.sample(before).overwrite(image).add();
            levels[i] = Some(Level {
                image,
                size,
                down,
                up: None,
            });
            before = image;
        }
        // From the last level up, each level upsamples toward the one below it.
        for i in (0..count.saturating_sub(1)).rev() {
            let below = levels[i + 1].expect("a level below").image;
            let level = levels[i].as_mut().expect("a level");
            let up = graph.compute(names.ups[i]);
            level.up = Some(up.sample(below).write(level.image).add());
        }
        Self {
            colors,
            size,
            levels,
        }
    }

    /// The colors it starts from, and their size.
    pub(crate) fn source(&self) -> (ImageId, [u32; 2]) {
        (self.colors, self.size)
    }

    /// The first level's image and its size, if it has one.
    pub(crate) fn first(&self) -> Option<(ImageId, [u32; 2])> {
        self.levels[0].map(|first| (first.image, first.size))
    }

    /// The pass into the first level, from the colors, which its user records.
    ///
    /// # Panics
    ///
    /// - If it has no levels.
    pub(crate) fn first_pass(&self) -> PassId {
        self.levels[0].expect("a chain's first level").down
    }
}

impl BloomPass {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        Ok(Self {
            first: pipeline("bloom first", c"first_main")?,
            down: pipeline("bloom down", c"down_main")?,
            up: pipeline("bloom up", c"up_main")?,
            composite: pipeline("bloom composite", c"composite_main")?,
        })
    }

    /// Declares in `graph` the bloom and color grading of the view's HDR `colors`, `size` pixels,
    /// in place.
    ///
    /// It declares the bloom only if `intensity` [`blooms`] the view (0 none, 1 only the first
    /// level), and color grading only if `grades`. If `late`, it declares no last pass: the
    /// frame's tonemapping blends [`Plan::late`] in, and the colors stay as they were.
    ///
    /// # Panics
    ///
    /// - If `late` and it grades or doesn't bloom, which need the last pass.
    pub(crate) fn plan(
        graph: &mut Graph,
        colors: ImageId,
        size: [u32; 2],
        intensity: f32,
        grades: bool,
        late: bool,
    ) -> Plan {
        let blooms = blooms(intensity, size);
        assert!(
            !late || (blooms && !grades),
            "only a bloom alone blends in as the view is tonemapped"
        );
        let names = ChainNames {
            images: [
                "bloom 1", "bloom 2", "bloom 3", "bloom 4", "bloom 5", "bloom 6", "bloom 7",
                "bloom 8",
            ],
            downs: [
                label!("bloom down 1"),
                label!("bloom down 2"),
                label!("bloom down 3"),
                label!("bloom down 4"),
                label!("bloom down 5"),
                label!("bloom down 6"),
                label!("bloom down 7"),
                label!("bloom down 8"),
            ],
            ups: [
                label!("bloom up 1"),
                label!("bloom up 2"),
                label!("bloom up 3"),
                label!("bloom up 4"),
                label!("bloom up 5"),
                label!("bloom up 6"),
                label!("bloom up 7"),
            ],
        };
        let count = if blooms { levels(size) } else { 0 };
        let chain = Chain::plan(graph, &names, colors, size, count);
        let label = match (blooms, grades) {
            (true, false) => label!("bloom"),
            (true, true) => label!("bloom and color grading"),
            (false, _) => label!("color grading"),
        };
        let composite = (!late).then(|| {
            let composite = graph.compute(label);
            let composite = match chain.first() {
                Some((first, _)) => composite.sample(first),
                None => composite,
            };
            composite.write(colors).add()
        });
        Plan {
            composite,
            chain,
            share: intensity.clamp(0.0, 1.0),
        }
    }

    /// Records `plan`.
    ///
    /// If it blooms, its last pass blends the first level in, unless the tonemapping does. That
    /// pass grades by `color_grading` unless that's the identity.
    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &Plan, color_grading: &ColorGrading) {
        let (colors, size) = plan.chain.source();
        let first = plan.chain.first();
        if let Some(first) = first {
            let pass = plan.chain.first_pass();
            dispatch(frame, pass, &self.first, (colors, size), first, 0.0);
            self.record_chain(frame, &plan.chain, |_| SHARE);
        }
        let Some(composite) = plan.composite else {
            return;
        };
        let grades = !color_grading.is_identity();
        let mut pass = frame.compute(composite);
        let does =
            (first.map_or(0, |_| BloomPush::BLOOMS)) | if grades { BloomPush::GRADES } else { 0 };
        let push = BloomPush {
            size,
            source_size: first.map_or([0; 2], |(_, size)| size),
            source: first.map_or(0, |(first, _)| pass.sampled(first)),
            target: pass.storage(colors, 0),
            share: plan.share,
            does,
            color_grading: if grades {
                color_grading.data()
            } else {
                ColorGradingData::NONE
            },
        };
        pass.set_pipeline(&self.composite);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1]);
    }

    /// Records `chain` past its first level: the other downsamples, then the upsamples from the
    /// last level up.
    ///
    /// `share` gives how far each level is lerped toward the one below, by the level's number from
    /// 1.
    pub(crate) fn record_chain(
        &self,
        frame: &mut Frame<'_>,
        chain: &Chain,
        share: impl Fn(usize) -> f32,
    ) {
        let image = |level: Level| (level.image, level.size);
        // Each level and the one below it, with the upper one's number.
        let pairs = || {
            (1..MOST)
                .zip(chain.levels.windows(2))
                .filter_map(|(number, pair)| {
                    let (level, below) = (pair[0]?, pair[1]?);
                    Some((number, level, below))
                })
        };
        for (_, level, below) in pairs() {
            let (source, target) = (image(level), image(below));
            dispatch(frame, below.down, &self.down, source, target, 0.0);
        }
        for (number, level, below) in pairs().rev() {
            let up = level.up.expect("each level but the last upsamples");
            let (source, target) = (image(below), image(level));
            dispatch(frame, up, &self.up, source, target, share(number));
        }
    }
}

/// Records a chain's `pass`: `pipeline` from `source` to `target`, each an image and its size.
fn dispatch(
    frame: &mut Frame<'_>,
    pass: PassId,
    pipeline: &ComputePipeline,
    (source, source_size): (ImageId, [u32; 2]),
    (target, size): (ImageId, [u32; 2]),
    share: f32,
) {
    let mut pass = frame.compute(pass);
    let push = BloomPush {
        size,
        source_size,
        source: pass.sampled(source),
        target: pass.storage(target, 0),
        share,
        does: 0,
        color_grading: ColorGradingData::NONE,
    };
    pass.set_pipeline(pipeline);
    pass.push_constants(bytemuck::bytes_of(&push));
    pass.dispatch([size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1]);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 5 levels at 1,280 by 720, 6 at 1,920 by 1,080, none under 32 pixels, at most 8. Each is half
    /// the one before, rounded up.
    #[test]
    fn the_chain_halves_the_view_to_between_16_and_32_texels() {
        assert_eq!(levels([1280, 720]), 5);
        assert_eq!(levels([1920, 1080]), 6);
        assert_eq!(levels([1080, 1920]), 6);
        assert_eq!(levels([31, 400]), 0);
        assert_eq!(levels([32, 32]), 1);
        assert_eq!(levels([0, 0]), 0);
        assert_eq!(levels([1 << 20, 1 << 20]), MOST);
        let view = [1920, 1080];
        let chain: Vec<[u32; 2]> = sizes(view).take(levels(view)).collect();
        let expected = [
            [960, 540],
            [480, 270],
            [240, 135],
            [120, 68],
            [60, 34],
            [30, 17],
        ];
        assert_eq!(chain, expected);
    }
}
