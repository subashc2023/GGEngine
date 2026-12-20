//! The bindless descriptor sets.
//!
//! A set holds every texture shaders sample, a fixed set of samplers, and the levels of the
//! storage images compute shaders write. There is one set per frame in flight. All sets have one
//! layout, and every pipeline shares it. Shaders pick a texture, sampler and storage image by index
//! and read buffers by device address, so nothing else is ever bound.
//!
//! A frame binds the set of its slot. A slot's view changes at once in the set of the frame being
//! recorded. It changes in each other set as that set's next frame begins, once the frame that
//! last used that set has finished.
//!
//! A texture slot that no texture holds shows the device's stand-in, a texel of transparent black:
//! from the stand-in's placing, and again once a freed slot's frames have finished. So an index
//! from stale data samples black, rather than a destroyed view that can fault the device.

use std::collections::HashSet;
use std::iter;
use std::sync::{Mutex, PoisonError};

use ash::vk;
use gg_core::{Error, Result};

use crate::codes;
use crate::frame::FRAMES_IN_FLIGHT;
use crate::{Device, vk_failed};

/// How many sets there are: one for each frame in flight.
const SETS: usize = FRAMES_IN_FLIGHT as usize;

/// How many textures the set holds. A device with descriptor indexing holds at least 500,000.
pub const TEXTURES: u32 = 65_536;

/// How many of the set's slots, from the first, are placed.
///
/// A texture in a placed slot names its slot, like [`Texture::placed`](crate::Texture::placed)
/// does, so its index is known before it's made. The other 4,096 slots are given out wherever one
/// is free.
pub const PLACED_TEXTURES: u32 = TEXTURES - 4_096;

/// How many storage images the set holds, a mip level each.
///
/// Compute shaders write and read them by index, in the general layout. A device with descriptor
/// indexing holds at least 500,000.
pub(crate) const STORAGE_IMAGES: u32 = 4_096;

/// The bytes of push constants every pipeline gets: 128, the most that every device allows.
/// Shaders see them from offset 0, in every stage.
pub(crate) const PUSH_CONSTANTS: u32 = 128;

/// A texture's filter and what lies past its edges. Shaders find the sampler in the set by
/// [`Sampler::index`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sampler {
    LinearClamp,
    NearestClamp,
    LinearRepeat,
    NearestRepeat,
    LinearMirror,
    NearestMirror,
}

impl Sampler {
    /// Every sampler, in the order of their indices.
    pub const ALL: [Self; 6] = [
        Self::LinearClamp,
        Self::NearestClamp,
        Self::LinearRepeat,
        Self::NearestRepeat,
        Self::LinearMirror,
        Self::NearestMirror,
    ];

    /// Where shaders find this sampler in the set's sampler array.
    pub fn index(self) -> u32 {
        self as u32
    }

    fn info(self) -> vk::SamplerCreateInfo<'static> {
        use vk::{Filter, SamplerMipmapMode as Mipmap};
        let (filter, mipmap) = match self {
            Self::LinearClamp | Self::LinearRepeat | Self::LinearMirror => {
                (Filter::LINEAR, Mipmap::LINEAR)
            }
            Self::NearestClamp | Self::NearestRepeat | Self::NearestMirror => {
                (Filter::NEAREST, Mipmap::NEAREST)
            }
        };
        let wrap = match self {
            Self::LinearClamp | Self::NearestClamp => Wrap::Clamp,
            Self::LinearRepeat | Self::NearestRepeat => Wrap::Repeat,
            Self::LinearMirror | Self::NearestMirror => Wrap::Mirror,
        };
        let address = wrap.address();
        vk::SamplerCreateInfo::default()
            .mag_filter(filter)
            .min_filter(filter)
            .mipmap_mode(mipmap)
            .address_mode_u(address)
            .address_mode_v(address)
            .address_mode_w(address)
            .max_lod(vk::LOD_CLAMP_NONE)
    }
}

/// What a sampler gives past a texture's edges: the edge texels, the texture repeated, or the
/// texture mirrored at each edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wrap {
    Clamp,
    Repeat,
    Mirror,
}

impl Wrap {
    const ALL: [Self; 3] = [Self::Clamp, Self::Repeat, Self::Mirror];

    /// The index of the anisotropic sampler that wraps this way. It comes after every [`Sampler`].
    ///
    /// The sampler is for models' textures. It filters linearly within and between mip levels,
    /// with up to 16 samples along the way a surface recedes. On lavapipe it takes no such samples;
    /// see `Candidate::anisotropy` in src/device/candidate.rs. It is not for sprites: its samples
    /// spread around the requested point and read past their texels.
    pub fn anisotropic(self) -> u32 {
        Sampler::ALL.len() as u32 + self as u32
    }

    fn address(self) -> vk::SamplerAddressMode {
        match self {
            Self::Clamp => vk::SamplerAddressMode::CLAMP_TO_EDGE,
            Self::Repeat => vk::SamplerAddressMode::REPEAT,
            Self::Mirror => vk::SamplerAddressMode::MIRRORED_REPEAT,
        }
    }

    /// The create info of this wrap's anisotropic sampler.
    ///
    /// It takes 16 samples at most: the least `maxSamplerAnisotropy` a device with anisotropy may
    /// have, which every Vulkan 1.4 device has. Without `anisotropy`, it filters only linearly.
    fn anisotropic_info(self, anisotropy: bool) -> vk::SamplerCreateInfo<'static> {
        let address = self.address();
        vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
            .address_mode_u(address)
            .address_mode_v(address)
            .address_mode_w(address)
            .anisotropy_enable(anisotropy)
            .max_anisotropy(16.0)
            .max_lod(vk::LOD_CLAMP_NONE)
    }
}

/// The index of the sampler that compares depth, after every [`Sampler`] and [`Wrap`]'s
/// anisotropic ones.
///
/// It's a `SamplerComparisonState` for `SampleCmp`, to sample a shadow map: an image of depth
/// ([`Graph::depth`](crate::Graph::depth)). Each of the four texels nearest the point gives 1 if
/// the depth compared is as near as the texel's or nearer, else 0. Depth runs from 1 at the near
/// plane. The four results filter linearly, like percentage-closer filtering takes them. Shaders
/// sample nothing else through it, and only by comparison.
///
/// It wraps across and down: past an edge it reads the texels of the opposite edge. A cached
/// shadow map is addressed round its edges, so a filter's taps across an edge must read the texels
/// on the other side.
pub const COMPARISON_SAMPLER: u32 = (Sampler::ALL.len() + Wrap::ALL.len()) as u32;

/// How many samplers the set has: every [`Sampler`], [`Wrap`]'s anisotropic ones, then the
/// comparison one.
pub const SAMPLERS: u32 = COMPARISON_SAMPLER + 1;

/// [`COMPARISON_SAMPLER`]'s create info.
fn comparison_info() -> vk::SamplerCreateInfo<'static> {
    let repeat = vk::SamplerAddressMode::REPEAT;
    vk::SamplerCreateInfo::default()
        .mag_filter(vk::Filter::LINEAR)
        .min_filter(vk::Filter::LINEAR)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(repeat)
        .address_mode_v(repeat)
        .address_mode_w(repeat)
        .compare_enable(true)
        .compare_op(vk::CompareOp::GREATER_OR_EQUAL)
}

/// The samplers' debug names, in the order of their indices.
fn sampler_names() -> impl Iterator<Item = String> {
    (Sampler::ALL
        .map(|kind| format!("{kind:?} sampler"))
        .into_iter())
    .chain(Wrap::ALL.map(|wrap| format!("Anisotropic{wrap:?} sampler")))
    .chain(iter::once("Comparison sampler".to_owned()))
}

/// The bindless sets and what goes with them.
///
/// That is their layout and pipeline layout, which texture slots are free, and the writes each set
/// takes as its next frame begins.
pub(crate) struct Bindless {
    samplers: Vec<vk::Sampler>,
    layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    /// One per frame in flight, in the order of their slots.
    sets: Vec<vk::DescriptorSet>,
    pipeline_layout: vk::PipelineLayout,
    /// Also held while writing a set, because Vulkan requires one thread at a time to write one.
    state: Mutex<State>,
}

struct State {
    slots: Slots,
    storage: StorageSlots,
    rewrites: Rewrites,
    /// The view free texture slots show, once [`Bindless::place_stand_in`] has placed it; null
    /// before.
    stand_in: vk::ImageView,
    /// Per set, the `vk::Buffer` currently written to binding 3, or null before
    /// [`Bindless::place_texture_slots`].
    texture_slots_bound: [vk::Buffer; SETS],
}

impl State {
    /// Redirects any queued binding 3 updates referencing retiring `buffer` (and any set bound to
    /// `buffer` with no newer update queued) to `stand_in` so no future frame binds `buffer`.
    fn retire_texture_slots_if(&mut self, buffer: vk::Buffer, stand_in: vk::Buffer, size: u64) {
        for slot in 0..SETS {
            if self.rewrites.texture_slots[slot].is_some_and(|(queued, _)| queued == buffer) {
                self.rewrites.texture_slots[slot] = if self.texture_slots_bound[slot] == stand_in {
                    None
                } else {
                    Some((stand_in, size))
                };
            } else if self.texture_slots_bound[slot] == buffer
                && self.rewrites.texture_slots[slot].is_none()
            {
                self.rewrites.texture_slots[slot] = Some((stand_in, size));
            }
        }
    }

    /// Clears references to `buffer` being destroyed, returning the set slots whose binding 3
    /// currently holds `buffer` and must be rewritten to `stand_in` immediately.
    fn release_texture_slots_if(
        &mut self,
        buffer: vk::Buffer,
        stand_in: vk::Buffer,
        size: u64,
    ) -> [bool; SETS] {
        let mut rewrite = [false; SETS];
        for (slot, needs_write) in rewrite.iter_mut().enumerate() {
            if self.texture_slots_bound[slot] == buffer {
                *needs_write = true;
                self.texture_slots_bound[slot] = stand_in;
                if self.rewrites.texture_slots[slot]
                    .is_some_and(|(queued, _)| queued == buffer || queued == stand_in)
                {
                    self.rewrites.texture_slots[slot] = None;
                }
            } else if self.rewrites.texture_slots[slot].is_some_and(|(queued, _)| queued == buffer)
            {
                self.rewrites.texture_slots[slot] = if self.texture_slots_bound[slot] == stand_in {
                    None
                } else {
                    Some((stand_in, size))
                };
            }
        }
        rewrite
    }
}

/// Which storage image slots are in use.
///
/// A slot in use holds a level of a storage image, or is retired until the GPU is done with the
/// frames that may write it. Each slot takes its view in every set at once and keeps the view
/// until freed.
struct StorageSlots {
    /// Slots whose views were destroyed, to reuse first.
    free: Vec<u32>,
    /// The first slot never used.
    next: u32,
}

impl StorageSlots {
    /// Takes a free slot for a level of the image `name`.
    fn take(&mut self, name: &str) -> Result<u32> {
        match self.free.pop() {
            Some(index) => Ok(index),
            None if self.next < STORAGE_IMAGES => {
                self.next += 1;
                Ok(self.next - 1)
            }
            None => Err(Error::new(
                codes::GPU_TOO_MANY_STORAGE_IMAGES,
                format!(
                    "a level of storage image {name:?} has no slot: the bindless set holds \
                     {STORAGE_IMAGES} storage images, and all are in use"
                ),
            )),
        }
    }
}

/// The views and buffer bindings queued for the sets of frames that may still be running.
///
/// Each update is written into its set as that set's next frame begins.
struct Rewrites {
    /// Per set, the texture slots to write and their views. A slot is in a list at most once, with
    /// the last view queued for it.
    queued: Vec<Vec<(u32, vk::ImageView)>>,
    /// Per set, the latest texture-slot table buffer queued for binding 3, if any.
    texture_slots: Vec<Option<(vk::Buffer, u64)>>,
}

impl Rewrites {
    fn new() -> Self {
        Self {
            queued: (0..SETS).map(|_| Vec::new()).collect(),
            texture_slots: vec![None; SETS],
        }
    }

    /// Notes that texture slot `index` took `view` in set `written`, and queues `view` in every
    /// other set.
    ///
    /// Set `written` was written at once. In each other set, `view` replaces any view queued
    /// before for the slot: the last wins. Nothing is queued for `written`, the set of the frame
    /// being recorded. Its list was emptied as that frame began, and only the frame being recorded
    /// queues.
    fn queue(&mut self, written: usize, index: u32, view: vk::ImageView) {
        debug_assert!(
            !self.queued[written].iter().any(|&(slot, _)| slot == index),
            "set {written} is the frame being recorded's, whose list its frame emptied as it began"
        );
        for (set, queued) in self.queued.iter_mut().enumerate() {
            if set == written {
                continue;
            }
            match queued.iter().position(|&(slot, _)| slot == index) {
                Some(at) => queued[at].1 = view,
                None => queued.push((index, view)),
            }
        }
    }

    /// Notes that binding 3 took `(buffer, size)` in set `written`, and queues it for every other
    /// set.
    fn queue_texture_slots(&mut self, written: usize, buffer: vk::Buffer, size: u64) {
        // Clears any stand-in queued for `written` if an earlier buffer bound in this same frame
        // was dropped before `buffer` replaced it.
        self.texture_slots[written] = None;
        for (set, queued) in self.texture_slots.iter_mut().enumerate() {
            if set != written {
                *queued = Some((buffer, size));
            }
        }
    }

    /// Forgets what's queued for binding 3 in every set, because it was written into them all.
    fn clear_texture_slots(&mut self) {
        self.texture_slots.fill(None);
    }

    /// Takes any binding 3 update queued for set `set`.
    fn take_texture_slots(&mut self, set: usize) -> Option<(vk::Buffer, u64)> {
        self.texture_slots[set].take()
    }

    /// Forgets what's queued for slot `index` in every set, because the slot was written into them
    /// all.
    fn clear(&mut self, index: u32) {
        for queued in &mut self.queued {
            queued.retain(|&(slot, _)| slot != index);
        }
    }

    /// Takes what's queued for set `set`, leaving its list empty with its memory.
    fn take(&mut self, set: usize) -> std::vec::Drain<'_, (u32, vk::ImageView)> {
        self.queued[set].drain(..)
    }
}

/// Which texture slots are in use. A slot in use holds a texture, or is retired until the GPU is
/// done with the frames that may sample it.
struct Slots {
    /// The placed slots in use.
    placed: HashSet<u32>,
    /// Unplaced slots whose textures were destroyed, to reuse first.
    free: Vec<u32>,
    /// The first unplaced slot never used.
    next: u32,
}

impl Slots {
    fn new() -> Self {
        Self {
            placed: HashSet::new(),
            free: Vec::new(),
            next: PLACED_TEXTURES,
        }
    }

    /// Takes a slot for the image `name`: `slot`, a placed one, or with `None` a free unplaced one.
    ///
    /// # Panics
    ///
    /// If `slot` isn't placed, or is in use.
    fn take(&mut self, slot: Option<u32>, name: &str) -> Result<u32> {
        if let Some(slot) = slot {
            assert!(
                slot < PLACED_TEXTURES,
                "texture slot {slot} isn't one of the {PLACED_TEXTURES} placed ones"
            );
            assert!(
                self.placed.insert(slot),
                "texture slot {slot} is in use, by a texture or by one the GPU may still sample"
            );
            return Ok(slot);
        }
        match self.free.pop() {
            Some(index) => Ok(index),
            None if self.next < TEXTURES => {
                self.next += 1;
                Ok(self.next - 1)
            }
            None => Err(Error::new(
                codes::GPU_TOO_MANY_TEXTURES,
                format!(
                    "image {name:?} has no slot: the bindless set gives out {} textures past the \
                     placed ones, and all are in use",
                    TEXTURES - PLACED_TEXTURES
                ),
            )),
        }
    }

    /// Frees `slot` for another texture.
    fn release(&mut self, slot: u32) {
        if slot < PLACED_TEXTURES {
            self.placed.remove(&slot);
        } else {
            self.free.push(slot);
        }
    }

    /// Whether placed slot `slot` is free to be reserved.
    fn is_placed_free(&self, slot: u32) -> bool {
        slot < PLACED_TEXTURES && !self.placed.contains(&slot)
    }
}

impl Bindless {
    /// Makes the sets. Their [`Wrap::anisotropic`] samplers filter anisotropically if `anisotropy`.
    ///
    /// # Safety
    ///
    /// The device must be live, with the bindless features enabled. It must outlive the set, and
    /// it must [`destroy`](Bindless::destroy) the set.
    pub(crate) unsafe fn new(device: &ash::Device, anisotropy: bool) -> Result<Self> {
        let mut bindless = Self {
            samplers: Vec::new(),
            layout: vk::DescriptorSetLayout::null(),
            pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
            pipeline_layout: vk::PipelineLayout::null(),
            state: Mutex::new(State {
                slots: Slots::new(),
                storage: StorageSlots {
                    free: Vec::new(),
                    next: 0,
                },
                rewrites: Rewrites::new(),
                stand_in: vk::ImageView::null(),
                texture_slots_bound: [vk::Buffer::null(); SETS],
            }),
        };
        // SAFETY: the caller guarantees the device. On failure, what was made so far is
        // destroyed, null handles included. Vulkan allows destroying null handles.
        let made = unsafe { bindless.make(device, anisotropy) };
        if made.is_err() {
            // SAFETY: as above.
            unsafe { bindless.destroy(device) };
        }
        made.map(|()| bindless)
    }

    /// # Safety
    ///
    /// As for [`Bindless::new`].
    unsafe fn make(&mut self, device: &ash::Device, anisotropy: bool) -> Result<()> {
        // SAFETY: the caller guarantees the device. Every handle is made from live ones, and
        // the infos outlive the calls.
        unsafe {
            let infos = (Sampler::ALL.map(Sampler::info).into_iter())
                .chain(Wrap::ALL.map(|wrap| wrap.anisotropic_info(anisotropy)))
                .chain(iter::once(comparison_info()));
            for (info, name) in infos.zip(sampler_names()) {
                let sampler = device
                    .create_sampler(&info, None)
                    .map_err(vk_failed("vkCreateSampler", format_args!("{name:?}")))?;
                self.samplers.push(sampler);
            }
            // Textures change while frames using other textures are in flight. A slot of the
            // recording frame's set changes while the frame before samples the slot through the
            // other set. Storage images come and go while frames using other storage images are in
            // flight.
            let texture_flags = vk::DescriptorBindingFlags::UPDATE_AFTER_BIND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING
                | vk::DescriptorBindingFlags::PARTIALLY_BOUND;
            let slot_table_flags = vk::DescriptorBindingFlags::UPDATE_AFTER_BIND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING;
            let binding_flags = [
                texture_flags,
                vk::DescriptorBindingFlags::empty(),
                texture_flags,
                slot_table_flags,
            ];
            let bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .descriptor_count(TEXTURES)
                    .stage_flags(vk::ShaderStageFlags::ALL),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::SAMPLER)
                    .descriptor_count(SAMPLERS)
                    .stage_flags(vk::ShaderStageFlags::ALL),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(STORAGE_IMAGES)
                    .stage_flags(vk::ShaderStageFlags::ALL),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(3)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::ALL),
            ];
            let mut flags_info = vk::DescriptorSetLayoutBindingFlagsCreateInfo::default()
                .binding_flags(&binding_flags);
            let layout_info = vk::DescriptorSetLayoutCreateInfo::default()
                .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
                .bindings(&bindings)
                .push_next(&mut flags_info);
            let contents = format_args!(
                "{TEXTURES} textures, {SAMPLERS} samplers, {STORAGE_IMAGES} storage images and 1 \
                 texture slot table"
            );
            self.layout = device
                .create_descriptor_set_layout(&layout_info, None)
                .map_err(vk_failed(
                    "vkCreateDescriptorSetLayout",
                    format_args!("\"bindless set layout\" of {contents}"),
                ))?;

            let sizes = [
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLED_IMAGE,
                    descriptor_count: TEXTURES * SETS as u32,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::SAMPLER,
                    descriptor_count: SAMPLERS * SETS as u32,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_IMAGE,
                    descriptor_count: STORAGE_IMAGES * SETS as u32,
                },
                vk::DescriptorPoolSize {
                    ty: vk::DescriptorType::STORAGE_BUFFER,
                    descriptor_count: SETS as u32,
                },
            ];
            let pool_info = vk::DescriptorPoolCreateInfo::default()
                .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND)
                .max_sets(SETS as u32)
                .pool_sizes(&sizes);
            self.pool = device
                .create_descriptor_pool(&pool_info, None)
                .map_err(vk_failed(
                    "vkCreateDescriptorPool",
                    format_args!("\"bindless pool\" of {SETS} sets of {contents}"),
                ))?;
            let layouts = [self.layout; SETS];
            let allocate_info = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(self.pool)
                .set_layouts(&layouts);
            self.sets = device
                .allocate_descriptor_sets(&allocate_info)
                .map_err(vk_failed("vkAllocateDescriptorSets", "the bindless sets"))?;
            // The samplers are written into each set once, before any pipeline uses it. They are
            // not made immutable in the layout. AMD's driver (25.10.30) reads immutable samplers
            // that shaders index non-uniformly as a sampler of zeros. A sampler of zeros filters by
            // the nearest texel and never leaves a texture's first level.
            let samplers: Vec<_> = (self.samplers.iter())
                .map(|&sampler| vk::DescriptorImageInfo::default().sampler(sampler))
                .collect();
            let writes: Vec<_> = (self.sets.iter())
                .map(|&set| {
                    vk::WriteDescriptorSet::default()
                        .dst_set(set)
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::SAMPLER)
                        .image_info(&samplers)
                })
                .collect();
            device.update_descriptor_sets(&writes, &[]);

            let push_constants = [vk::PushConstantRange {
                stage_flags: vk::ShaderStageFlags::ALL,
                offset: 0,
                size: PUSH_CONSTANTS,
            }];
            let pipeline_layout_info = vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&layouts[..1])
                .push_constant_ranges(&push_constants);
            self.pipeline_layout = device
                .create_pipeline_layout(&pipeline_layout_info, None)
                .map_err(vk_failed(
                    "vkCreatePipelineLayout",
                    format_args!(
                        "\"bindless pipeline layout\" with {PUSH_CONSTANTS} bytes of push constants"
                    ),
                ))?;
        }
        Ok(())
    }

    /// The set frames of slot `slot` bind.
    pub(crate) fn set(&self, slot: usize) -> vk::DescriptorSet {
        self.sets[slot]
    }

    /// Names the samplers, sets, layouts and pool.
    ///
    /// # Safety
    ///
    /// `device` must be the sets'.
    pub(crate) unsafe fn set_names(&self, device: &Device) {
        // SAFETY: the caller guarantees the objects are the device's. The objects live as long as
        // the sets.
        unsafe {
            for (&sampler, name) in self.samplers.iter().zip(sampler_names()) {
                device.set_name(sampler, &name);
            }
            device.set_name(self.layout, "bindless set layout");
            device.set_name(self.pool, "bindless pool");
            for (slot, &set) in self.sets.iter().enumerate() {
                device.set_name(set, &format!("bindless set {slot}"));
            }
            device.set_name(self.pipeline_layout, "bindless pipeline layout");
        }
    }

    /// The layout every pipeline uses.
    pub(crate) fn pipeline_layout(&self) -> vk::PipelineLayout {
        self.pipeline_layout
    }

    /// Puts `view`, of the image `name`, in a texture slot and returns the slot's index.
    ///
    /// The slot is `slot`, a placed one, or with `None` a free unplaced one. This is
    /// [`Bindless::reserve`], then [`Bindless::write`].
    ///
    /// # Safety
    ///
    /// As for [`Bindless::write`], except the slot: the slot is free as it's reserved.
    ///
    /// # Panics
    ///
    /// Like [`Bindless::reserve`].
    pub(crate) unsafe fn add(
        &self,
        device: &ash::Device,
        view: vk::ImageView,
        slot: Option<u32>,
        name: &str,
    ) -> Result<u32> {
        let index = self.reserve(slot, name)?;
        // SAFETY: the caller guarantees the device and view. No frame uses the slot, because it was
        // free when it was reserved.
        unsafe { self.write(device, view, index) };
        Ok(index)
    }

    /// Takes a texture slot for a view of the image `name`, and returns the slot's index.
    ///
    /// The slot is `slot`, a placed one, or with `None` a free unplaced one. [`Bindless::write`]
    /// puts the view in it. A texture reserves its slot before making its image, so a refused slot
    /// leaks nothing.
    ///
    /// # Panics
    ///
    /// If `slot` isn't placed, or is in use.
    pub(crate) fn reserve(&self, slot: Option<u32>, name: &str) -> Result<u32> {
        self.lock().slots.take(slot, name)
    }

    /// Whether placed texture slot `slot` is currently free to be reserved.
    pub(crate) fn is_placed_slot_free(&self, slot: u32) -> bool {
        self.lock().slots.is_placed_free(slot)
    }

    /// Puts `view` in texture slot `index` in every set at once.
    ///
    /// [`Bindless::reserve`] gave `index`. This is for a slot just reserved, which no frame uses.
    ///
    /// # Safety
    ///
    /// `device` must be the sets'. `view` must be a live view of a sampled image of `device`, in
    /// the shader-read-only layout whenever a shader samples it. No submitted frame the GPU may
    /// still run may use the slot, because the binding's flags allow updating only while unused.
    /// A frame still recording takes the new view.
    pub(crate) unsafe fn write(&self, device: &ash::Device, view: vk::ImageView, index: u32) {
        let mut state = self.lock();
        for set in 0..SETS {
            // SAFETY: the caller guarantees the device and view, and that no submitted frame uses
            // the slot. The lock is held.
            unsafe { write_slot(device, self.sets[set], index, view) };
        }
        // A view queued before for a texture that had the slot must not write over the new view.
        state.rewrites.clear(index);
    }

    /// Puts `view` in texture slot `index`, which frames the GPU may still run may sample through
    /// their sets.
    ///
    /// The view goes in at once in the set of slot `recording`, the frame being recorded. It goes
    /// in each other set as that set's next frame begins ([`Bindless::apply`]), once the frame that
    /// last used that set has finished. The view the slot held stays in use until then, so it
    /// retires by frames like any resource.
    ///
    /// # Safety
    ///
    /// - `device` must be the sets'.
    /// - `view` must be as for [`Bindless::write`].
    /// - `recording` must be the slot of the frame being recorded. No submitted frame the GPU may
    ///   still run uses that slot's set: the frame that last used it has finished.
    /// - `view` must also live until the frame being recorded has finished, like a view that
    ///   retires by frames. Each other set takes it as that set's next frame begins, having waited
    ///   only for frames before this one.
    pub(crate) unsafe fn rewrite(
        &self,
        device: &ash::Device,
        view: vk::ImageView,
        index: u32,
        recording: usize,
    ) {
        let mut state = self.lock();
        // SAFETY: the caller guarantees the device, the view and the set. The lock is held.
        unsafe { write_slot(device, self.sets[recording], index, view) };
        state.rewrites.queue(recording, index, view);
    }

    /// Writes the views and texture-slot buffer [`Bindless::rewrite`] and
    /// [`Bindless::rewrite_texture_slots`] queued for the set of slot `slot` into that set. It
    /// runs as the slot's next frame begins.
    ///
    /// # Safety
    ///
    /// `device` must be the sets'. No submitted frame the GPU may still run may use the set: the
    /// frame that last used the slot has finished.
    pub(crate) unsafe fn apply(&self, device: &ash::Device, slot: usize) {
        let mut state = self.lock();
        for (index, view) in state.rewrites.take(slot) {
            // SAFETY: the caller guarantees the device and the set. The lock is held. The view was
            // queued by a frame begun since the set's last frame, on another set. The view lives
            // until that frame has finished, as `rewrite` requires. The frame beginning has waited
            // only for the set's last frame, and destroyed only what no later frame may use. So the
            // view is live.
            unsafe { write_slot(device, self.sets[slot], index, view) };
        }
        if let Some((buffer, size)) = state.rewrites.take_texture_slots(slot) {
            // SAFETY: same as above; `retire_texture_slots_if` redirects any dropped buffer to the
            // stand-in before a future frame can apply it, so `buffer` is live.
            unsafe { write_texture_slots(device, self.sets[slot], buffer, size) };
            state.texture_slots_bound[slot] = buffer;
        }
    }

    /// Writes `buffer` (of `size` bytes) to binding 3 in every set at once, before any frame runs.
    ///
    /// # Safety
    ///
    /// - `device` must be the sets'. No submitted frame may be using the sets.
    /// - `buffer` must be a live storage buffer of `device` with at least `size` bytes, and must
    ///   outlive any frame using it.
    pub(crate) unsafe fn place_texture_slots(
        &self,
        device: &ash::Device,
        buffer: vk::Buffer,
        size: u64,
    ) {
        let mut state = self.lock();
        for &set in &self.sets {
            // SAFETY: the caller guarantees the device and buffer, and that no frame uses the sets.
            unsafe { write_texture_slots(device, set, buffer, size) };
        }
        state.texture_slots_bound.fill(buffer);
        state.rewrites.clear_texture_slots();
    }

    /// Writes `buffer` (of `size` bytes) to binding 3 in set `recording` now and queues it for all
    /// other sets when their next frames begin.
    ///
    /// # Safety
    ///
    /// - `device` must be the sets'.
    /// - `buffer` must be a live storage buffer of `device` with at least `size` bytes, and must
    ///   retire by frames so it outlives the recording frame and any other set that applies it.
    /// - `recording` must be the slot of the frame being recorded, whose previous frame has
    ///   finished.
    pub(crate) unsafe fn rewrite_texture_slots(
        &self,
        device: &ash::Device,
        buffer: vk::Buffer,
        size: u64,
        recording: usize,
    ) {
        let mut state = self.lock();
        // SAFETY: the caller guarantees the device, buffer, and recording set. The lock is held.
        unsafe { write_texture_slots(device, self.sets[recording], buffer, size) };
        state.texture_slots_bound[recording] = buffer;
        state.rewrites.queue_texture_slots(recording, buffer, size);
    }

    /// Redirects pending binding 3 updates for a retiring `buffer` to `stand_in` so no future
    /// frame binds `buffer` while it waits to be destroyed.
    pub(crate) fn retire_texture_slots_if(
        &self,
        buffer: vk::Buffer,
        stand_in: vk::Buffer,
        stand_in_size: u64,
    ) {
        self.lock()
            .retire_texture_slots_if(buffer, stand_in, stand_in_size);
    }

    /// Reverts any bindless set still referencing `buffer` at binding 3 back to `stand_in` before
    /// `buffer` is destroyed, and clears any stale queued rewrite referencing `buffer`.
    ///
    /// # Safety
    ///
    /// - `device` must be the sets'.
    /// - `stand_in` must be a live storage buffer of `device` with at least `stand_in_size` bytes.
    /// - Every submitted GPU frame that may use `buffer` must have finished.
    pub(crate) unsafe fn release_texture_slots_if(
        &self,
        device: &ash::Device,
        buffer: vk::Buffer,
        stand_in: vk::Buffer,
        stand_in_size: u64,
    ) {
        let mut state = self.lock();
        let rewrite = state.release_texture_slots_if(buffer, stand_in, stand_in_size);
        for (slot, needs_write) in rewrite.into_iter().enumerate() {
            if needs_write {
                // SAFETY: the caller guarantees `device` and `stand_in`, and that every frame
                // using `buffer` has finished. No later frame on `slot` can hold `buffer`, because
                // `retire_texture_slots_if` redirected `slot` before it began. The lock is held.
                unsafe { write_texture_slots(device, self.sets[slot], stand_in, stand_in_size) };
            }
        }
    }

    /// Puts `view` in every texture slot of every set, and in each slot freed from now on.
    ///
    /// The device places its stand-in once, before any texture takes a slot.
    ///
    /// # Safety
    ///
    /// - `device` must be the sets'. No frame may have been submitted yet.
    /// - `view` must be a live view of a 2D sampled image of `device`, in the shader-read-only
    ///   layout. It must live until the sets are destroyed.
    pub(crate) unsafe fn place_stand_in(&self, device: &ash::Device, view: vk::ImageView) {
        let mut state = self.lock();
        state.stand_in = view;
        let image_info = vec![
            vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
            TEXTURES as usize
        ];
        let writes: Vec<_> = (self.sets.iter())
            .map(|&set| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&image_info)
            })
            .collect();
        // SAFETY: the caller guarantees the device and view, and that no frame uses the sets. The
        // lock is held.
        unsafe { device.update_descriptor_sets(&writes, &[]) };
    }

    /// Frees a texture slot once the GPU is done with the frames that may use the slot, or at
    /// once for a slot reserved and never written. The slot shows the stand-in again in every set.
    ///
    /// # Safety
    ///
    /// `device` must be the sets'. No submitted frame the GPU may still run may use the slot.
    pub(crate) unsafe fn remove(&self, device: &ash::Device, index: u32) {
        let mut state = self.lock();
        state.slots.release(index);
        // A view queued for the slot is its last texture's, which is gone.
        state.rewrites.clear(index);
        if state.stand_in != vk::ImageView::null() {
            for &set in &self.sets {
                // SAFETY: the caller guarantees the device, and that no submitted frame uses the
                // slot. The stand-in lives as long as the sets. The lock is held.
                unsafe { write_slot(device, set, index, state.stand_in) };
            }
        }
    }

    /// Puts `view`, of a level of the storage image `name`, in a free storage slot in every set at
    /// once, and returns the slot's index.
    ///
    /// # Safety
    ///
    /// `device` must be the sets'. `view` must be a live view of one level of a storage image of
    /// `device`, in the general layout whenever a shader reads or writes it. No frame uses the
    /// slot, because it is free as it's taken.
    pub(crate) unsafe fn add_storage(
        &self,
        device: &ash::Device,
        view: vk::ImageView,
        name: &str,
    ) -> Result<u32> {
        let mut state = self.lock();
        let index = state.storage.take(name)?;
        let image_info = [vk::DescriptorImageInfo::default()
            .image_view(view)
            .image_layout(vk::ImageLayout::GENERAL)];
        for &set in &self.sets {
            let write = vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(2)
                .dst_array_element(index)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&image_info);
            // SAFETY: the caller guarantees the device and view, and that no frame uses the slot.
            // The lock is held.
            unsafe { device.update_descriptor_sets(&[write], &[]) };
        }
        Ok(index)
    }

    /// Frees a storage slot, once the GPU is done with the frames that may use it.
    pub(crate) fn remove_storage(&self, index: u32) {
        self.lock().storage.free.push(index);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // Neither the slot list nor the queues are ever left half-changed.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// # Safety
    ///
    /// `device` must be the sets', and the GPU must be done with them.
    pub(crate) unsafe fn destroy(&self, device: &ash::Device) {
        // SAFETY: the caller guarantees the device and that the GPU is done. Null handles are
        // allowed, and destroying the pool frees the sets.
        unsafe {
            device.destroy_pipeline_layout(self.pipeline_layout, None);
            device.destroy_descriptor_pool(self.pool, None);
            device.destroy_descriptor_set_layout(self.layout, None);
            for &sampler in &self.samplers {
                device.destroy_sampler(sampler, None);
            }
        }
    }
}

/// Puts `buffer` (of `size` bytes) in binding 3 of `set`.
///
/// # Safety
///
/// - `device` must be `set`'s.
/// - `buffer` must be a live storage buffer of `device` with at least `size` bytes.
/// - No submitted frame the GPU may still run may use the set.
/// - The lock must be held.
unsafe fn write_texture_slots(
    device: &ash::Device,
    set: vk::DescriptorSet,
    buffer: vk::Buffer,
    size: u64,
) {
    let buffer_info = [vk::DescriptorBufferInfo::default()
        .buffer(buffer)
        .offset(0)
        .range(size)];
    let write = vk::WriteDescriptorSet::default()
        .dst_set(set)
        .dst_binding(3)
        .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
        .buffer_info(&buffer_info);
    // SAFETY: the caller guarantees it.
    unsafe { device.update_descriptor_sets(&[write], &[]) };
}

/// Puts `view` in texture slot `index` of `set`.
///
/// # Safety
///
/// - `device` must be `set`'s.
/// - `view` must be as for [`Bindless::write`].
/// - No submitted frame the GPU may still run may use the set.
/// - The lock must be held.
unsafe fn write_slot(
    device: &ash::Device,
    set: vk::DescriptorSet,
    index: u32,
    view: vk::ImageView,
) {
    let image_info = [vk::DescriptorImageInfo::default()
        .image_view(view)
        .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
    let write = vk::WriteDescriptorSet::default()
        .dst_set(set)
        .dst_binding(0)
        .dst_array_element(index)
        .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
        .image_info(&image_info);
    // SAFETY: the caller guarantees it.
    unsafe { device.update_descriptor_sets(&[write], &[]) };
}

#[cfg(test)]
mod tests {
    use ash::vk::Handle;

    use super::*;

    /// A view queued for a slot reaches every set except the one written at once, as each set's
    /// turn comes.
    ///
    /// A later view queued by the same frame replaces it in the sets not yet reached. A view
    /// queued by the next frame, whose set took the first view as it began, is owed to the first
    /// frame's set.
    #[test]
    fn a_rewrite_reaches_each_other_set_in_turn_and_the_last_queued_wins() {
        let view = |n: u64| vk::ImageView::from_raw(n);
        let mut rewrites = Rewrites::new();
        rewrites.queue(0, 5, view(1));
        rewrites.queue(0, 9, view(2));
        rewrites.queue(0, 5, view(3));
        assert!(
            rewrites.take(0).next().is_none(),
            "set 0 was written at once"
        );
        // Set 1's frame begins, taking what it's owed, then changes slot 5 again.
        assert_eq!(
            rewrites.take(1).collect::<Vec<_>>(),
            [(5, view(3)), (9, view(2))]
        );
        rewrites.queue(1, 5, view(4));
        assert_eq!(rewrites.take(0).collect::<Vec<_>>(), [(5, view(4))]);
        assert!(rewrites.take(0).next().is_none(), "taken once");
        assert!(rewrites.take(1).next().is_none());
        // A slot written into every set at once owes no set anything, no matter what was queued.
        rewrites.queue(0, 7, view(4));
        rewrites.queue(1, 8, view(5));
        rewrites.clear(7);
        assert!(rewrites.take(1).next().is_none());
        assert_eq!(rewrites.take(0).collect::<Vec<_>>(), [(8, view(5))]);

        // Binding 3 (texture slot table) updates follow the same per-set queueing.
        let buf = |n: u64| vk::Buffer::from_raw(n);
        rewrites.queue_texture_slots(0, buf(10), 64);
        rewrites.queue_texture_slots(0, buf(11), 128);
        assert_eq!(rewrites.take_texture_slots(0), None);
        assert_eq!(rewrites.take_texture_slots(1), Some((buf(11), 128)));
        assert_eq!(rewrites.take_texture_slots(1), None);
        rewrites.queue_texture_slots(1, buf(12), 256);
        rewrites.clear_texture_slots();
        assert_eq!(rewrites.take_texture_slots(0), None);
    }

    #[test]
    fn placed_slots_come_back_once_released_and_the_rest_are_given_out_past_them() {
        let mut slots = Slots::new();
        assert!(slots.is_placed_free(7));
        assert!(!slots.is_placed_free(PLACED_TEXTURES));
        assert_eq!(slots.take(Some(7), "a").ok(), Some(7));
        assert!(!slots.is_placed_free(7));
        assert_eq!(slots.take(None, "b").ok(), Some(PLACED_TEXTURES));
        assert_eq!(slots.take(None, "c").ok(), Some(PLACED_TEXTURES + 1));
        slots.release(7);
        assert!(slots.is_placed_free(7));
        slots.release(PLACED_TEXTURES);
        assert_eq!(slots.take(Some(7), "d").ok(), Some(7));
        assert_eq!(slots.take(None, "e").ok(), Some(PLACED_TEXTURES));
    }

    #[test]
    #[should_panic(expected = "texture slot 7 is in use")]
    fn a_placed_slot_in_use_is_refused() {
        let mut slots = Slots::new();
        let _ = slots.take(Some(7), "a");
        let _ = slots.take(Some(7), "b");
    }

    #[test]
    #[should_panic(expected = "isn't one of the")]
    fn only_the_placed_slots_can_be_placed() {
        let _ = Slots::new().take(Some(PLACED_TEXTURES), "a");
    }

    #[test]
    fn the_slots_given_out_run_out_at_the_end_of_the_set() {
        let mut slots = Slots::new();
        for _ in PLACED_TEXTURES..TEXTURES {
            assert!(slots.take(None, "given out").is_ok());
        }
        let error = slots.take(None, "one too many").expect_err("no slot left");
        assert_eq!(error.code(), codes::GPU_TOO_MANY_TEXTURES);
        assert!(error.to_string().contains("\"one too many\""), "{error}");
    }

    #[test]
    fn storage_slots_run_out_at_the_end_and_come_back_once_freed() {
        let mut slots = StorageSlots {
            free: Vec::new(),
            next: 0,
        };
        for expected in 0..STORAGE_IMAGES {
            assert_eq!(slots.take("given out").ok(), Some(expected));
        }
        let error = slots.take("one too many").expect_err("no slot left");
        assert_eq!(error.code(), codes::GPU_TOO_MANY_STORAGE_IMAGES);
        slots.free.push(7);
        assert_eq!(slots.take("again").ok(), Some(7));
    }

    /// Retiring or destroying a buffer bound or queued at binding 3 reverts stale slots to the
    /// stand-in without clobbering newer queued buffers.
    #[test]
    fn releasing_texture_slots_reverts_bound_and_queued_state_without_clobbering_newer_buffers() {
        let buf = |n: u64| vk::Buffer::from_raw(n);
        let stand_in = buf(1);
        let b1 = buf(10);
        let b2 = buf(20);
        let mut state = State {
            slots: Slots::new(),
            storage: StorageSlots {
                free: Vec::new(),
                next: 0,
            },
            rewrites: Rewrites::new(),
            stand_in: vk::ImageView::null(),
            texture_slots_bound: [stand_in; SETS],
        };

        // Frame 1 (slot 0) binds b1; slot 1 still holds stand_in with b1 queued.
        state.texture_slots_bound[0] = b1;
        state.rewrites.queue_texture_slots(0, b1, 64);
        assert_eq!(state.rewrites.texture_slots, [None, Some((b1, 64))]);

        // Destroying b1 while idle rewrites slot 0 to stand_in and clears slot 1's stale queue.
        let rewrite = state.release_texture_slots_if(b1, stand_in, 4);
        assert_eq!(rewrite, [true, false]);
        assert_eq!(state.texture_slots_bound, [stand_in; SETS]);
        assert_eq!(state.rewrites.texture_slots, [None, None]);

        // Retiring b1 while frame 1 is in flight queues stand_in for slot 0 and clears slot 1.
        state.texture_slots_bound = [b1, stand_in];
        state.rewrites.queue_texture_slots(0, b1, 64);
        state.retire_texture_slots_if(b1, stand_in, 4);
        assert_eq!(state.rewrites.texture_slots, [Some((stand_in, 4)), None]);
        // When b1 finishes and is released, slot 0 rewrites immediately and clears the redundant
        // queued stand_in.
        let rewrite = state.release_texture_slots_if(b1, stand_in, 4);
        assert_eq!(rewrite, [true, false]);
        assert_eq!(state.texture_slots_bound, [stand_in; SETS]);
        assert_eq!(state.rewrites.texture_slots, [None, None]);

        // Normal table growth: slot 0 holds b1 with newer b2 queued, slot 1 holds b2.
        // Retiring and releasing b1 must NOT clobber b2 queued for slot 0.
        state.texture_slots_bound = [b1, b2];
        state.rewrites.queue_texture_slots(1, b2, 128);
        state.retire_texture_slots_if(b1, stand_in, 4);
        assert_eq!(state.rewrites.texture_slots, [Some((b2, 128)), None]);
        let rewrite = state.release_texture_slots_if(b1, stand_in, 4);
        assert_eq!(rewrite, [true, false]);
        assert_eq!(state.texture_slots_bound, [stand_in, b2]);
        assert_eq!(state.rewrites.texture_slots, [Some((b2, 128)), None]);

        // Dropping b1 and binding b2 in the same recording frame clears the stand-in queued on the
        // recording slot.
        state.texture_slots_bound = [b1, stand_in];
        state.rewrites.clear_texture_slots();
        state.rewrites.queue_texture_slots(0, b1, 64);
        state.retire_texture_slots_if(b1, stand_in, 4);
        state.texture_slots_bound[0] = b2;
        state.rewrites.queue_texture_slots(0, b2, 128);
        assert_eq!(state.rewrites.texture_slots, [None, Some((b2, 128))]);
    }
}
