//! Passes that draw: rendering into the attachments a graph's pass declares, and its draws.
//!
//! The SAFETY comments here lean on what the parent module keeps:
//! - [`Frames::begin`] begins a slot's commands and resets its arena only once the GPU has finished
//!   the slot's last frame, and they record until the frame is submitted.
//! - `Frame::outside_pass` checks that no pass is open; only a pass's drop closes one.
//! - `Frame::open_pass` has placed the barriers that put each image a pass uses in the layout it
//!   uses it in.
//!
//! [`Frames::begin`]: crate::Frames::begin

use std::ffi::CStr;
use std::marker::PhantomData;
use std::ops::Range;

use ash::vk;
use gg_core::Result;

use super::graph::{BufferId, BufferUse, ImageDecl, ImageId, ImageKind, PassId, PassKind, Use};
use super::{Frame, Upload};
use crate::{Device, Faces, Format, GpuBuffer, Pipeline};

impl<'a> Frame<'a> {
    /// Records `pass`, a drawing pass of the frame's graph.
    ///
    /// `pass` must be the graph's next to record. Attachments are cleared or kept as declared.
    /// Unless kept, depth clears to 0, as far away as depth goes, and IDs clear to 0, for none.
    /// Rendering ends when the pass is dropped. Returns `None`, recording nothing, for a pass into
    /// a swapchain with no image ready this frame. The first target always has one.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open.
    /// - `pass` isn't the graph's next, or doesn't draw.
    /// - It draws over or samples a target that no pass has drawn into since the target was made
    ///   or its swapchain's image was acquired.
    /// - Its attachments aren't all its color target's size (its depth's, for a pass of only
    ///   depth), or are larger than the device's viewports reach, as [`Pass::set_viewport`] says.
    /// - The pixels it's limited to ([`RenderPass::within`](crate::RenderPass::within)) reach past
    ///   its attachments.
    pub fn render(&mut self, pass: PassId) -> Option<Pass<'_, 'a>> {
        let decl = self.take_pass(pass, PassKind::Render);
        let graph = self.graph;
        let uses = graph.uses(pass);
        let color =
            (uses.iter()).find_map(|&(image, use_)| matches!(use_, Use::Color(_)).then_some(image));
        if let Some(color) = color
            && let ImageDecl::Target(target) = graph.images[color.0 as usize]
            && self.frames.images[target].is_none()
        {
            return None;
        }
        // Size and format go by the color target, or by the depth (one of the graph's own) for a
        // pass of only depth.
        let first = color.unwrap_or_else(|| {
            (uses.iter())
                .find_map(|&(image, use_)| matches!(use_, Use::Depth { .. }).then_some(image))
                .expect("a pass that draws has a color target or depth, as it was checked to")
        });
        // Sizes are checked before recording, so a refusal records nothing.
        let (_, _, extent) = self.parts(first);
        // The pixels the pass draws into: all of them, unless it was added within some.
        let area = match decl.area {
            None => extent.into(),
            Some((origin, size)) => {
                let fits = |origin: u32, size: u32, most: u32| {
                    origin.checked_add(size).is_some_and(|end| end <= most)
                };
                assert!(
                    fits(origin[0], size[0], extent.width)
                        && fits(origin[1], size[1], extent.height),
                    "pass {:?} draws within {size:?} pixels at {origin:?}, past its {}x{} images",
                    decl.label,
                    extent.width,
                    extent.height
                );
                vk::Rect2D {
                    offset: vk::Offset2D {
                        x: origin[0] as i32,
                        y: origin[1] as i32,
                    },
                    extent: vk::Extent2D {
                        width: size[0],
                        height: size[1],
                    },
                }
            }
        };
        for &(image, use_) in uses {
            let (_, _, size) = self.parts(image);
            assert!(
                use_ == Use::Sampled || size == extent,
                "pass {:?} draws into images of one size, {}x{}, but image {} is {}x{}",
                decl.label,
                extent.width,
                extent.height,
                image.0,
                size.width,
                size.height
            );
        }
        self.open_pass(pass);
        let mut format = match color {
            Some(color) => Format::new(self.format_of(color)),
            None => Format::new(vk::Format::UNDEFINED),
        };
        let mut color_attachment = None;
        let mut ids_attachment = None;
        let mut motion_attachment = None;
        let mut lit_attachment = None;
        let mut depth_attachment = None;
        for &(image, use_) in uses {
            let (_, view, _) = self.parts(image);
            // The attachment is kept for later passes unless this is the last use of an image of
            // the graph's own.
            let store = if self.frames.transients.last_use(image) == Some(pass.0 as usize) {
                vk::AttachmentStoreOp::DONT_CARE
            } else {
                vk::AttachmentStoreOp::STORE
            };
            let attachment = vk::RenderingAttachmentInfo::default()
                .image_view(view)
                .image_layout(use_.access().layout)
                .store_op(store);
            let load = |kept| {
                if kept {
                    vk::AttachmentLoadOp::LOAD
                } else {
                    vk::AttachmentLoadOp::CLEAR
                }
            };
            match use_ {
                Use::Color(clear) => {
                    // A visibility buffer's or IDs' integers clear to 0, as the graph checked.
                    let kind = graph.kind(image);
                    let integers = matches!(kind, Some(ImageKind::Visibility | ImageKind::Ids));
                    let color = if integers {
                        vk::ClearColorValue { uint32: [0; 4] }
                    } else {
                        vk::ClearColorValue {
                            float32: clear.unwrap_or_default(),
                        }
                    };
                    color_attachment = Some(
                        attachment
                            .load_op(clear.map_or(vk::AttachmentLoadOp::LOAD, |_| {
                                vk::AttachmentLoadOp::CLEAR
                            }))
                            .clear_value(vk::ClearValue { color }),
                    );
                }
                Use::Ids { kept } => {
                    format = format.with_ids();
                    ids_attachment =
                        Some(attachment.load_op(load(kept)).clear_value(vk::ClearValue {
                            color: vk::ClearColorValue { uint32: [0; 4] },
                        }));
                }
                Use::Motion { kept } => {
                    format = format.with_motion();
                    motion_attachment =
                        Some(attachment.load_op(load(kept)).clear_value(vk::ClearValue {
                            color: vk::ClearColorValue { float32: [0.0; 4] },
                        }));
                }
                Use::Lit { kept } => {
                    format = format.with_lit();
                    lit_attachment =
                        Some(attachment.load_op(load(kept)).clear_value(vk::ClearValue {
                            color: vk::ClearColorValue { float32: [0.0; 4] },
                        }));
                }
                Use::Depth { kept } => {
                    format = format.with_depth();
                    depth_attachment =
                        Some(attachment.load_op(load(kept)).clear_value(vk::ClearValue {
                            depth_stencil: vk::ClearDepthStencilValue {
                                depth: 0.0,
                                stencil: 0,
                            },
                        }));
                }
                Use::Sampled
                | Use::ComputeSampled
                | Use::Storage { .. }
                | Use::CopySource
                | Use::CopyDestination => {}
            }
        }
        // Pack present color attachments contiguously in order: color, IDs, motion, lit.
        let mut attachments = [vk::RenderingAttachmentInfo::default(); 4];
        let mut colors = 0;
        for attachment in [
            color_attachment,
            ids_attachment,
            motion_attachment,
            lit_attachment,
        ]
        .into_iter()
        .flatten()
        {
            attachments[colors] = attachment;
            colors += 1;
        }
        let attachments = &attachments[..colors];
        let mut rendering = vk::RenderingInfo::default()
            .render_area(area)
            .layer_count(1)
            .color_attachments(attachments);
        if let Some(depth) = &depth_attachment {
            rendering = rendering.depth_attachment(depth);
        }
        let device = &self.frames.device;
        let viewport = viewport(device, [0, 0], [extent.width, extent.height]);
        let commands = self.commands();
        let raw = device.raw();
        let (cull_mode, front_face) = Faces::Both.state();
        // SAFETY: the commands are recording outside a pass. The images and views live until the
        // frame has finished: the swapchain waits for its frames before destroying its images, and
        // an offscreen image or one of the graph's own retires until then. The area lies within
        // the attachments, and the scissor keeps the draws inside it. Every pipeline takes its
        // faces as dynamic state. A draw needs that state set, and binding a pipeline doesn't
        // change it.
        unsafe {
            raw.cmd_begin_rendering(commands, &rendering);
            raw.cmd_set_viewport(commands, 0, &[viewport]);
            raw.cmd_set_scissor(commands, 0, &[area]);
            raw.cmd_set_cull_mode(commands, cull_mode);
            raw.cmd_set_front_face(commands, front_face);
        }
        self.rendering = true;
        Some(Pass {
            frame: self,
            extent,
            area,
            format,
            uses: decl.uses.clone(),
            buffer_uses: decl.buffer_uses.clone(),
            labels: 0,
            pipeline_set: false,
            mesh_pipeline: false,
        })
    }
}

/// Rendering into a frame's target, which ends when the pass is dropped. A forgotten pass stays
/// open, and the frame's next call catches it.
///
/// Draws read geometry and data through addresses pushed as push constants. The addresses are of
/// [`Upload`]s, [`GpuBuffer`]s or the buffers the pass reads. Draws take indices from uploads and
/// GPU buffers. They take textures from the bindless set, the pass's sampled images among them.
/// Indirect draws take their commands from a buffer the pass takes commands from.
pub struct Pass<'p, 'a> {
    frame: &'p mut Frame<'a>,
    extent: vk::Extent2D,
    /// The pixels it draws into: every scissor keeps within them.
    area: vk::Rect2D,
    format: Format,
    /// Its uses, in its graph's.
    uses: Range<usize>,
    /// Its uses of buffers, in its graph's.
    buffer_uses: Range<usize>,
    /// How many labels inside it are open; its drop closes them.
    labels: u32,
    /// Whether a pipeline is set. Draws need one.
    pipeline_set: bool,
    /// Whether the last pipeline set draws through a mesh shader.
    mesh_pipeline: bool,
}

impl<'a> Pass<'_, 'a> {
    /// The target's width and height in pixels.
    pub fn size(&self) -> [u32; 2] {
        [self.extent.width, self.extent.height]
    }

    /// The formats of the pass's color target, IDs, motion, lit mask and depth, for those it has.
    /// Its pipelines must be made for them.
    pub fn format(&self) -> Format {
        self.format
    }

    /// The index in the bindless set that shaders sample `image` through. The pass samples
    /// `image` only during the pass, as its graph declared.
    ///
    /// # Panics
    ///
    /// If the pass doesn't sample `image`.
    pub fn sampled(&self, image: ImageId) -> u32 {
        let graph = self.frame.graph;
        assert!(
            graph.uses[self.uses.clone()].contains(&(image, Use::Sampled)),
            "a pass samples only the images it was added sampling, and not image {}",
            image.0
        );
        self.frame.sampled_index(image)
    }

    /// The address that shaders read `buffer` through. The pass reads `buffer` or takes commands
    /// from it only during the pass, as its graph declared.
    ///
    /// # Panics
    ///
    /// If the pass neither reads `buffer` nor takes commands from it.
    pub fn address(&self, buffer: BufferId) -> u64 {
        assert!(
            self.declared(buffer, BufferUse::Read) || self.declared(buffer, BufferUse::Indirect),
            "a pass reads only the buffers it was added reading, and not buffer {}",
            buffer.0
        );
        self.frame.buffer_parts(buffer).0
    }

    fn declared(&self, buffer: BufferId, use_: BufferUse) -> bool {
        self.frame.graph.buffer_uses[self.buffer_uses.clone()].contains(&(buffer, use_))
    }

    /// See [`Frame::upload`].
    pub fn upload(&mut self, bytes: &[u8]) -> Result<Upload<'a>> {
        self.frame.upload(bytes)
    }

    /// Opens a label `name`. Captures show the draws after it under the label, until
    /// [`Pass::end_label`] closes it or the pass ends.
    pub fn begin_label(&mut self, name: &CStr) {
        // SAFETY: the commands are recording.
        unsafe { self.frame.frames.device.begin_label(self.commands(), name) };
        self.labels += 1;
    }

    /// Closes the label opened last inside the pass.
    ///
    /// # Panics
    ///
    /// If none is open.
    pub fn end_label(&mut self) {
        assert!(self.labels > 0, "a pass closes only the labels it opened");
        // SAFETY: the commands are recording, with a label of the pass's open.
        unsafe { self.frame.frames.device.end_label(self.commands()) };
        self.labels -= 1;
    }

    /// Sets the pipeline the draws that follow use.
    ///
    /// # Panics
    ///
    /// If the pipeline isn't made for the pass's formats, or another device made it.
    pub fn set_pipeline(&mut self, pipeline: &Pipeline) {
        self.frame
            .frames
            .device
            .check_made("the pipeline", pipeline.device());
        assert_eq!(
            pipeline.format(),
            self.format,
            "a pipeline is made for the formats of the pass it draws in: its target's, its IDs', \
             its motion's, its lit mask's and its depth image's"
        );
        self.pipeline_set = true;
        self.mesh_pipeline = pipeline.mesh();
        // SAFETY: the commands are recording inside a pass whose formats (target's, IDs', motion's,
        // lit mask's and depth image's) are the pipeline's, and the pipeline retires until the
        // frame has finished.
        unsafe {
            self.frame.frames.device.raw().cmd_bind_pipeline(
                self.commands(),
                vk::PipelineBindPoint::GRAPHICS,
                pipeline.raw(),
            );
        }
    }

    /// Maps clip space onto the `size` pixels at `origin` for the draws that follow. It also keeps
    /// those draws inside those pixels, as [`Pass::set_scissor`] clips them.
    ///
    /// # Panics
    ///
    /// If `size` has no area, or the viewport is larger than the device's `maxViewportDimensions`
    /// or reaches past its `viewportBoundsRange`.
    pub fn set_viewport(&mut self, origin: [u32; 2], size: [u32; 2]) {
        let viewport = viewport(&self.frame.frames.device, origin, size);
        // SAFETY: the commands are recording, and the viewport keeps within the device's limits.
        unsafe {
            self.frame
                .frames
                .device
                .raw()
                .cmd_set_viewport(self.commands(), 0, &[viewport]);
        }
        self.set_scissor(origin, size);
    }

    /// Makes the draws that follow draw only the triangles `faces` names. A pass starts out
    /// drawing both.
    pub fn set_faces(&mut self, faces: Faces) {
        let (cull_mode, front_face) = faces.state();
        let raw = self.frame.frames.device.raw();
        let commands = self.commands();
        // SAFETY: the commands are recording, and every pipeline takes its faces as dynamic state.
        unsafe {
            raw.cmd_set_cull_mode(commands, cull_mode);
            raw.cmd_set_front_face(commands, front_face);
        }
    }

    /// Limits the draws that follow to the `size` pixels at `origin`, clipped to the pixels the
    /// pass draws into: its target's, or those it was added
    /// [within](crate::RenderPass::within).
    pub fn set_scissor(&mut self, origin: [u32; 2], size: [u32; 2]) {
        let area = self.area;
        let first = [area.offset.x as u32, area.offset.y as u32];
        let end = [first[0] + area.extent.width, first[1] + area.extent.height];
        let from = [0, 1].map(|axis| origin[axis].clamp(first[axis], end[axis]));
        let to = [0, 1].map(|axis| {
            let to = origin[axis].saturating_add(size[axis]);
            to.clamp(from[axis], end[axis])
        });
        let scissor = vk::Rect2D {
            offset: vk::Offset2D {
                x: from[0] as i32,
                y: from[1] as i32,
            },
            extent: vk::Extent2D {
                width: to[0] - from[0],
                height: to[1] - from[1],
            },
        };
        // SAFETY: the commands are recording, and the scissor lies within the pass's pixels.
        unsafe {
            self.frame
                .frames
                .device
                .raw()
                .cmd_set_scissor(self.commands(), 0, &[scissor]);
        }
    }

    /// Sets the push constants, from offset 0, that the following draws see in every stage.
    ///
    /// # Panics
    ///
    /// If `bytes` is longer than 128 bytes or isn't a whole number of 4-byte words.
    pub fn push_constants(&mut self, bytes: &[u8]) {
        self.frame.push_constants(bytes);
    }

    /// Draws `vertices` vertices, `instances` times, with the pipeline set last. The vertex shader
    /// sees each vertex's index, from 0, as `SV_VulkanVertexID`, and each instance's as
    /// `SV_VulkanInstanceID`.
    ///
    /// # Panics
    ///
    /// If no pipeline is set.
    pub fn draw(&mut self, vertices: u32, instances: u32) {
        self.check_vertices();
        // SAFETY: the commands are recording inside a pass with a pipeline set.
        unsafe {
            self.frame
                .frames
                .device
                .raw()
                .cmd_draw(self.commands(), vertices, instances, 0, 0);
        }
    }

    /// Draws `count` of `indices`, starting `first` indices in, `instances` times, with the
    /// pipeline set last. The vertex shader sees each instance's index, from 0, as
    /// `SV_VulkanInstanceID`, and each index offset by `vertex_offset`.
    ///
    /// # Panics
    ///
    /// If no pipeline is set, the indices are a buffer no frame has filled or another device
    /// made, or the indices drawn run past the end of `indices`.
    pub fn draw_indexed<'i>(
        &mut self,
        indices: impl Into<Indices<'i>>,
        first: u32,
        count: u32,
        vertex_offset: i32,
        instances: u32,
    ) {
        let indices = indices.into();
        self.frame
            .frames
            .device
            .check_made("the indices' buffer", indices.device);
        self.check_vertices();
        assert!(
            u64::from(first) + u64::from(count) <= indices.count,
            "{count} indices from index {first} run past the {} there are",
            indices.count
        );
        // SAFETY: the commands are recording inside a pass with a pipeline set, and the indices
        // drawn are within their buffer. The buffer lives until the frame has finished: an
        // upload's arena is reset only after that, and a GPU buffer retires until then.
        unsafe {
            let raw = self.frame.frames.device.raw();
            raw.cmd_bind_index_buffer(
                self.commands(),
                indices.buffer,
                indices.offset,
                vk::IndexType::UINT32,
            );
            raw.cmd_draw_indexed(self.commands(), count, instances, first, vertex_offset, 0);
        }
    }

    /// Draws `indices` with the pipeline set last, as each of the `count` commands from byte
    /// `offset` of `commands` says, in order, in one call. `commands` is a buffer the pass takes
    /// commands from, and an earlier pass wrote it.
    ///
    /// A command is a `VkDrawIndexedIndirectCommand`, five 32-bit words: index count, instance
    /// count, first index, what each index is offset by, and first instance. The vertex shader sees
    /// instance indices counted from the first as `SV_VulkanInstanceID`. What wrote the commands
    /// is trusted to keep the indices they draw within `indices`, the way shaders are trusted with
    /// addresses.
    ///
    /// # Panics
    ///
    /// If no pipeline is set, the pass doesn't take commands from `commands`, the commands aren't
    /// 4-byte aligned or run past the buffer's end, there are more than the device's
    /// `maxDrawIndirectCount`, or the indices are a buffer no frame has filled or another device
    /// made.
    pub fn draw_indexed_indirect<'i>(
        &mut self,
        indices: impl Into<Indices<'i>>,
        commands: BufferId,
        offset: u64,
        count: u32,
    ) {
        let indices = indices.into();
        self.frame
            .frames
            .device
            .check_made("the indices' buffer", indices.device);
        self.draw_indexed_indirect_raw(indices.buffer, indices.offset, commands, offset, count);
    }

    /// Draws 32-bit indices from graph buffer `indices` with the pipeline set last, using `count`
    /// indirect commands starting at byte `offset` of `commands`.
    ///
    /// `indices` must be declared with [`RenderPass::index_buffer`](crate::RenderPass::index_buffer)
    /// and `commands` with [`RenderPass::indirect`](crate::RenderPass::indirect), both written by
    /// earlier passes. Each command is a `VkDrawIndexedIndirectCommand`, as in
    /// [`Pass::draw_indexed_indirect`].
    ///
    /// # Panics
    ///
    /// - No pipeline is set, or the one set draws through a mesh shader.
    /// - The pass doesn't take indices from `indices` or commands from `commands`.
    /// - The commands aren't 4-byte aligned or run past `commands`'s end.
    /// - `count` exceeds the device's `maxDrawIndirectCount`.
    pub fn draw_indexed_indirect_buffer(
        &mut self,
        indices: BufferId,
        commands: BufferId,
        offset: u64,
        count: u32,
    ) {
        self.check_vertices();
        assert!(
            self.declared(indices, BufferUse::Index),
            "a pass takes indices only from the buffers it was added taking them from, and not \
             buffer {}",
            indices.0
        );
        let raw_indices = self.frame.frames.transients.buffer(indices).raw();
        self.draw_indexed_indirect_raw(raw_indices, 0, commands, offset, count);
    }

    /// Binds `indices` at `indices_offset` as 32-bit indices and draws `count` indirect commands
    /// from byte `offset` of `commands`.
    fn draw_indexed_indirect_raw(
        &mut self,
        indices: vk::Buffer,
        indices_offset: u64,
        commands: BufferId,
        offset: u64,
        count: u32,
    ) {
        /// A `VkDrawIndexedIndirectCommand`'s bytes.
        const COMMAND: u64 = 20;
        self.check_vertices();
        let device = &self.frame.frames.device;
        let most = device.limits().max_draw_indirect_count;
        assert!(
            count <= most,
            "{count} indirect draws in a call, but {} takes up to {most}",
            device.name()
        );
        let buffer = self.command_buffer(commands, offset, COMMAND * u64::from(count));
        // SAFETY: the commands are recording inside a pass with a pipeline set, after the barriers
        // that let draws read both `indices` and `commands`, which lie within their buffers. The
        // device takes that many in a call: it has `multiDrawIndirect`, or it would have been
        // refused. Both buffers live until the frame has finished: an upload's arena resets and
        // GPU or graph buffers retire only after that.
        unsafe {
            let raw = self.frame.frames.device.raw();
            raw.cmd_bind_index_buffer(
                self.commands(),
                indices,
                indices_offset,
                vk::IndexType::UINT32,
            );
            raw.cmd_draw_indexed_indirect(self.commands(), buffer, offset, count, COMMAND as u32);
        }
    }

    /// Draws with the pipeline set last, as the command at byte `offset` of `commands` says.
    /// `commands` is a buffer the pass takes commands from, and an earlier pass wrote it.
    ///
    /// The command is a `VkDrawIndirectCommand`, four 32-bit words: vertex count, instance count,
    /// first vertex, first instance. The vertex shader sees indices counted from the first as
    /// `SV_VulkanVertexID` and `SV_VulkanInstanceID`.
    ///
    /// # Panics
    ///
    /// If no pipeline is set or the one set draws through a mesh shader, the pass doesn't take
    /// commands from `commands`, or the command isn't 4-byte aligned or runs past the buffer's end.
    pub fn draw_indirect(&mut self, commands: BufferId, offset: u64) {
        /// A `VkDrawIndirectCommand`'s bytes.
        const COMMAND: u64 = 16;
        self.check_vertices();
        let buffer = self.command_buffer(commands, offset, COMMAND);
        // SAFETY: the commands are recording inside a pass with a pipeline set, after the barrier
        // that lets draws read the command. The command lies within its buffer. The buffer lives
        // until the frame has finished, as the graph's own buffers retire until then.
        unsafe {
            let raw = self.frame.frames.device.raw();
            raw.cmd_draw_indirect(self.commands(), buffer, offset, 1, COMMAND as u32);
        }
    }

    /// Draws through the mesh shader of the pipeline set last, as the command at byte `offset` of
    /// `commands` says. `commands` is a buffer the pass takes commands from, and an earlier pass
    /// wrote it.
    ///
    /// The command is a `VkDrawMeshTasksIndirectCommandEXT`, three 32-bit words: workgroups
    /// across, down and deep. The mesh shader sees each as `SV_GroupID`. What wrote the command is
    /// trusted to keep the workgroups within the device's limits, the way shaders are trusted with
    /// addresses.
    ///
    /// # Panics
    ///
    /// If no pipeline is set or the one set doesn't draw through a mesh shader, the pass doesn't
    /// take commands from `commands`, or the command isn't 4-byte aligned or runs past the
    /// buffer's end.
    pub fn draw_mesh_tasks_indirect(&mut self, commands: BufferId, offset: u64) {
        /// A `VkDrawMeshTasksIndirectCommandEXT`'s bytes.
        const COMMAND: u64 = 12;
        assert!(
            self.pipeline_set && self.mesh_pipeline,
            "a draw through a mesh shader needs a pipeline of one set first"
        );
        let buffer = self.command_buffer(commands, offset, COMMAND);
        let device = &self.frame.frames.device;
        let mesh_shader = (device.mesh_shader_fn()).expect("a mesh shader's pipeline's device");
        // SAFETY: as for `draw_indirect`. The pipeline set draws through a mesh shader. Only a
        // device whose mesh shaders are enabled makes such a pipeline, as `Pipeline::graphics`
        // asserts.
        unsafe {
            mesh_shader.cmd_draw_mesh_tasks_indirect(
                self.commands(),
                buffer,
                offset,
                1,
                COMMAND as u32,
            );
        }
    }

    /// Checks that a pipeline is set for a draw of vertices. Every draw except
    /// [`draw_mesh_tasks_indirect`](Self::draw_mesh_tasks_indirect) draws vertices.
    fn check_vertices(&self) {
        assert!(self.pipeline_set, "a draw needs a pipeline set first");
        assert!(
            !self.mesh_pipeline,
            "a pipeline that draws through a mesh shader draws through draw_mesh_tasks_indirect"
        );
    }

    /// The buffer of the graph's own `commands`, whose `size` bytes at `offset` are commands for
    /// the pass's indirect draws.
    ///
    /// # Panics
    ///
    /// If the pass doesn't take commands from `commands`, or the commands aren't 4-byte aligned or
    /// run past the buffer's end.
    fn command_buffer(&self, commands: BufferId, offset: u64, size: u64) -> vk::Buffer {
        assert!(
            self.declared(commands, BufferUse::Indirect),
            "a pass takes commands only from the buffers it was added taking them from, and not \
             buffer {}",
            commands.0
        );
        let held = self.frame.buffer_parts(commands).1;
        assert!(
            offset.is_multiple_of(4) && offset.checked_add(size).is_some_and(|end| end <= held),
            "{size} bytes of commands at byte {offset} of a buffer of {held}: commands are 4-byte \
             aligned, within their buffer"
        );
        self.frame.frames.transients.buffer(commands).raw()
    }

    fn commands(&self) -> vk::CommandBuffer {
        self.frame.commands()
    }
}

impl Drop for Pass<'_, '_> {
    fn drop(&mut self) {
        let device = &self.frame.frames.device;
        let commands = self.frame.commands();
        // SAFETY: the commands are recording inside the pass this ends, with its labels open.
        unsafe {
            for _ in 0..self.labels {
                device.end_label(commands);
            }
            device.raw().cmd_end_rendering(commands);
        }
        self.frame.rendering = false;
        self.frame.close_pass();
    }
}

/// The viewport over the `size` pixels at `origin`, within `device`'s limits.
///
/// # Panics
///
/// If `size` has no area, or the viewport is larger than the device's `maxViewportDimensions` or
/// reaches past its `viewportBoundsRange`, which the driver doesn't check.
fn viewport(device: &Device, origin: [u32; 2], size: [u32; 2]) -> vk::Viewport {
    assert!(
        size[0] > 0 && size[1] > 0,
        "a viewport has an area; got {size:?}"
    );
    let limits = device.limits();
    let [max_width, max_height] = limits.max_viewport_dimensions;
    assert!(
        size[0] <= max_width && size[1] <= max_height,
        "a {}x{} viewport, but {} draws viewports of up to {max_width}x{max_height}",
        size[0],
        size[1],
        device.name()
    );
    let viewport = vk::Viewport {
        x: origin[0] as f32,
        y: origin[1] as f32,
        width: size[0] as f32,
        height: size[1] as f32,
        min_depth: 0.0,
        max_depth: 1.0,
    };
    // The origin is never negative, so only the far bound can be crossed.
    let bound = f64::from(limits.viewport_bounds_range[1]);
    assert!(
        f64::from(viewport.x) + f64::from(viewport.width) <= bound
            && f64::from(viewport.y) + f64::from(viewport.height) <= bound,
        "a {}x{} viewport at {origin:?}, but {}'s viewports reach at most {bound} pixels from \
         the origin",
        size[0],
        size[1],
        device.name()
    );
    viewport
}

/// The 32-bit indices a draw takes: an [`Upload`] of the frame's, or a [`GpuBuffer`] a frame has
/// filled, from its start.
#[derive(Clone, Copy, Debug)]
pub struct Indices<'a> {
    buffer: vk::Buffer,
    offset: u64,
    /// How many indices there are.
    count: u64,
    /// The handle of the device that made the buffer.
    device: vk::Device,
    /// Borrows what holds the indices, so that it outlives the draw's recording.
    holder: PhantomData<&'a ()>,
}

impl<'a> From<Upload<'a>> for Indices<'a> {
    fn from(upload: Upload<'a>) -> Self {
        Self {
            buffer: upload.buffer,
            offset: upload.offset,
            count: upload.size / 4,
            device: upload.device,
            holder: PhantomData,
        }
    }
}

impl<'a> From<&'a GpuBuffer> for Indices<'a> {
    /// # Panics
    ///
    /// If no frame has filled the buffer: its indices are undefined until then, and a later fill
    /// in the same frame would race the draw.
    fn from(buffer: &'a GpuBuffer) -> Self {
        assert!(
            buffer.written(),
            "a buffer is drawn once a frame has filled it; its indices are undefined until then"
        );
        Self {
            buffer: buffer.raw(),
            offset: 0,
            count: buffer.size() / 4,
            device: buffer.device(),
            holder: PhantomData,
        }
    }
}
