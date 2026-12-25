//! How far the GPU got through a frame, so a hang names the pass it's in.
//!
//! After each pass, the GPU writes the frame's number into the pass's own word of memory the CPU
//! reads. The first of a frame's passes whose word has another number is the one the GPU hasn't
//! finished. [`Marks::progress`] says so in the messages of a slow wait, a hang and a lost device.
//!
//! A word's write waits for the pass's stages, and so for every pass before it in those stages. It
//! holds back no pass after it. Passes the GPU runs side by side are named by the first of them.
//!
//! Under KosmicKrisp, the CPU reads a word only once the Metal encoder it's written in ends. Passes
//! that compute one after another share an encoder, with the word of the pass that drew before
//! them. So the messages name the first and the last of such a run.

use std::fmt;
use std::sync::Arc;

use ash::vk;
use gg_core::Result;
use gg_core::profile::Label;

use super::FRAMES_IN_FLIGHT;
use super::graph::PassKind;
use crate::Device;
use crate::buffer::Buffer;
use crate::vma::Memory;

/// The passes of a frame that are marked. Those past it go unmarked.
const MOST: usize = 1024;

/// A pass's word, in bytes.
const WORD: u64 = 4;

/// The words the GPU writes, and the passes they're for.
pub(crate) struct Marks {
    /// [`MOST`] words for each slot, in slot order.
    words: Buffer,
    slots: Vec<Marked>,
    /// Whether the CPU reads a word only once its encoder ends.
    by_encoder: bool,
    /// Whether the pass being recorded began a new encoder.
    began: bool,
}

/// The passes a slot's last frame recorded, in order, each with its word.
struct Marked {
    frame: u64,
    /// Each with whether the CPU reads the words before it by the time it runs.
    passes: Vec<(Label, bool)>,
}

impl Marks {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let size = FRAMES_IN_FLIGHT * MOST as u64 * WORD;
        let usage = vk::BufferUsageFlags::TRANSFER_DST;
        let marked = |_| Marked {
            frame: 0,
            passes: Vec::with_capacity(MOST),
        };
        Ok(Self {
            words: Buffer::new(device, size, usage, Memory::Readback, "passes finished")?,
            slots: (0..FRAMES_IN_FLIGHT).map(marked).collect(),
            by_encoder: device.timestamps_need_render_pass(),
            began: true,
        })
    }

    /// Readies slot `slot` for `frame`, once the slot's last frame has finished.
    pub(crate) fn begin_frame(&mut self, slot: usize, frame: u64) {
        let slot = &mut self.slots[slot];
        slot.frame = frame;
        slot.passes.clear();
    }

    /// Notes whether the pass about to be recorded begins a new encoder: it draws, or an empty
    /// render pass came before it.
    pub(crate) fn begin(&mut self, encoder: bool) {
        self.began = encoder || !self.by_encoder;
    }

    /// Has the GPU mark the pass just recorded in `commands`, named `label` and of `kind`, as
    /// finished.
    pub(crate) fn mark(
        &mut self,
        device: &Device,
        commands: vk::CommandBuffer,
        slot: usize,
        label: Label,
        kind: PassKind,
    ) {
        let (at, slot) = (word(slot, 0), &mut self.slots[slot]);
        if slot.passes.len() == MOST {
            return;
        }
        let at = at + slot.passes.len() as u64 * WORD;
        slot.passes.push((label, self.began));
        let stages = match kind {
            PassKind::Render => vk::PipelineStageFlags2::ALL_GRAPHICS,
            PassKind::Compute => vk::PipelineStageFlags2::COMPUTE_SHADER,
            PassKind::ReadIds | PassKind::ReadImage | PassKind::ReadBack | PassKind::CopyDepth => {
                vk::PipelineStageFlags2::COPY
            }
            PassKind::Build => vk::PipelineStageFlags2::ALL_COMMANDS,
        };
        let finished = vk::MemoryBarrier2::default()
            .src_stage_mask(stages)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY);
        let to_host = vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)
            .buffer(self.words.raw())
            .offset(at)
            .size(WORD);
        let raw = device.raw();
        // SAFETY: the commands are recording outside a pass. The word lies within the slot's part
        // of the buffer, which nothing else writes until the slot's frame has finished, and the
        // buffer lives as long as the frames, which wait for theirs before they go.
        unsafe {
            raw.cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().memory_barriers(std::slice::from_ref(&finished)),
            );
            raw.cmd_fill_buffer(commands, self.words.raw(), at, WORD, slot.frame as u32);
            raw.cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default()
                    .buffer_memory_barriers(std::slice::from_ref(&to_host)),
            );
        }
    }

    /// How far the GPU has got as it's shown, for the end of a message.
    pub(crate) fn progress(marks: Option<&Self>) -> impl fmt::Display {
        fmt::from_fn(move |f| marks.map_or(Ok(()), |marks| marks.show(f)))
    }

    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut slots: Vec<(usize, &Marked)> = self.slots.iter().enumerate().collect();
        slots.sort_by_key(|(_, marked)| marked.frame);
        for (slot, Marked { frame, passes }) in slots {
            let unfinished = (0..passes.len()).find(|&pass| {
                let mut written = [0; WORD as usize];
                let read = self.words.read_into(word(slot, pass), &mut written);
                read.is_ok() && u32::from_ne_bytes(written) != *frame as u32
            });
            if let Some(first) = unfinished {
                let (name, _) = passes[first];
                let run = passes[first + 1..].iter().take_while(|(_, began)| !began);
                match run.last() {
                    None => write!(f, ", with the GPU in pass {name:?}")?,
                    Some((last, _)) => write!(f, ", with the GPU in passes {name:?} to {last:?}")?,
                }
                write!(f, " of frame {frame}")?;
                return match first.checked_sub(1) {
                    Some(before) => write!(f, ", past {:?}", passes[before].0),
                    None => Ok(()),
                };
            }
        }
        write!(f, ", with every pass finished")
    }
}

/// Where the word of slot `slot`'s `pass`th pass is.
fn word(slot: usize, pass: usize) -> u64 {
    (slot * MOST + pass) as u64 * WORD
}
