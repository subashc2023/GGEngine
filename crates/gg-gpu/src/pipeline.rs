//! Graphics pipelines, for dynamic rendering, and compute pipelines.
//!
//! Both are made from SPIR-V with the bindless set's layout.

use std::ffi::CStr;
use std::io::Cursor;
use std::iter;
use std::sync::Arc;

use ash::vk;
use gg_core::{Error, Result};
use tracing::debug;

use crate::codes;
use crate::device::Retired;
use crate::frame::graph::ImageKind;
use crate::{Device, vk_error, vk_failed};

/// The pixel formats of what a pass renders into. Pipelines are made for them.
///
/// It holds the pass's color target's format, the IDs', motion's and lit mask's formats if the
/// pass has them, and the depth's if it has depth, as a [`Graph`]'s passes declare them. A pass of
/// only depth holds only the depth's.
///
/// [`Graph`]: crate::Graph
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    /// `UNDEFINED` for a pass of only depth.
    pub(crate) color: vk::Format,
    /// `UNDEFINED` for a pass without IDs.
    pub(crate) ids: vk::Format,
    /// `UNDEFINED` for a pass without motion.
    pub(crate) motion: vk::Format,
    /// `UNDEFINED` for a pass without a lit-pixel mask.
    pub(crate) lit: vk::Format,
    /// `UNDEFINED` for a pass without depth.
    pub(crate) depth: vk::Format,
}

impl Format {
    /// The format of a [`Graph`]'s high-dynamic-range images ([`Graph::hdr`]), 16-bit floats,
    /// without IDs or depth.
    ///
    /// [`Graph`]: crate::Graph
    /// [`Graph::hdr`]: crate::Graph::hdr
    pub const HDR: Self = Self::new(ImageKind::Hdr.format());

    /// The format of a visibility buffer ([`Graph::visibility`]), without IDs or depth.
    ///
    /// It is two 32-bit unsigned integers a pixel. A pipeline into one writes them at location 0.
    /// It blends only as [`Blend::Opaque`], because integers don't blend.
    ///
    /// [`Graph::visibility`]: crate::Graph::visibility
    pub const VISIBILITY: Self = Self::new(ImageKind::Visibility.format());

    /// The format of a pass whose only target is an image of IDs
    /// ([`RenderPass::ids_alone`](crate::RenderPass::ids_alone)).
    ///
    /// A pipeline into one writes them at location 0, and blends only as [`Blend::Opaque`].
    pub const IDS: Self = Self::new(ImageKind::Ids.format());

    /// The format of a pass whose only color target is an image of motion ([`Graph::motion`]).
    ///
    /// A pipeline into one writes motion at location 0, as 16-bit floats in RGBA.
    ///
    /// [`Graph::motion`]: crate::Graph::motion
    pub const MOTION: Self = Self::new(ImageKind::Motion.format());

    /// The format of a pass drawing only depth, as into a shadow map ([`Graph::depth`]).
    ///
    /// [`Graph::depth`]: crate::Graph::depth
    pub const DEPTH: Self = Self::new(vk::Format::UNDEFINED).with_depth();

    /// A target's format, `color`, without IDs, motion, lit mask or depth.
    pub(crate) const fn new(color: vk::Format) -> Self {
        Self {
            color,
            ids: vk::Format::UNDEFINED,
            motion: vk::Format::UNDEFINED,
            lit: vk::Format::UNDEFINED,
            depth: vk::Format::UNDEFINED,
        }
    }

    /// This format with IDs' ([`RenderPass::ids`](crate::RenderPass::ids)), a second color target.
    pub const fn with_ids(self) -> Self {
        Self {
            ids: ImageKind::Ids.format(),
            ..self
        }
    }

    /// This format with motion's ([`RenderPass::motion`](crate::RenderPass::motion)), as an extra
    /// color target.
    ///
    /// Motion binds at location 2 beside IDs, or at location 1 without IDs, as 16-bit floats in
    /// RGBA. Pipelines write full RGBA or raise only W, as [`GraphicsDesc::format`] says.
    pub const fn with_motion(self) -> Self {
        Self {
            motion: ImageKind::Motion.format(),
            ..self
        }
    }

    /// This format with the lit-pixel mask ([`RenderPass::lit`](crate::RenderPass::lit)).
    ///
    /// The mask binds after motion (location 3 beside color, IDs and motion) and uses the same
    /// blend state as the primary color target.
    pub const fn with_lit(self) -> Self {
        Self {
            lit: ImageKind::Lit.format(),
            ..self
        }
    }

    /// This format with depth's ([`RenderPass::depth`](crate::RenderPass::depth)).
    pub const fn with_depth(self) -> Self {
        Self {
            depth: ImageKind::Depth.format(),
            ..self
        }
    }

    fn has_color(self) -> bool {
        self.color != vk::Format::UNDEFINED
    }

    fn has_ids(self) -> bool {
        self.ids != vk::Format::UNDEFINED
    }

    fn has_motion(self) -> bool {
        self.motion != vk::Format::UNDEFINED
    }

    /// Whether this format attaches a lit-pixel mask.
    pub fn has_lit(self) -> bool {
        self.lit != vk::Format::UNDEFINED
    }

    fn has_depth(self) -> bool {
        self.depth != vk::Format::UNDEFINED
    }
}

/// How a pipeline's output combines with what's already in the target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blend {
    /// The output replaces it.
    Opaque,
    /// The output goes over it by its alpha, and its color isn't multiplied by its alpha. This is
    /// straight alpha, as images store it.
    Alpha,
    /// The output, its color already multiplied by its alpha, goes over it.
    PremultipliedAlpha,
    /// The output goes over it as in [`PremultipliedAlpha`](Self::PremultipliedAlpha), but its
    /// alpha is the share of what's there that still shows: 0 for what hides it whole.
    ///
    /// The target's alpha becomes the product of those shares, from the 1 it's cleared to. Half
    /// floats hold a share near 0 to 11 bits, where a coverage near 1 has steps of 2^-11. Over
    /// bright light, those steps show as bands in the dark.
    Through,
    /// It's multiplied by the output's color, as by what a filter lets through; its alpha stays.
    Multiply,
    /// The output's color adds to it, and its alpha becomes the larger of the two. In a
    /// [`Format::HDR`](crate::Format::HDR) target cleared to 0, colors sum in any order, and alpha
    /// keeps the largest.
    Summed,
    /// The output adds to it, its alpha too.
    Added,
}

impl Blend {
    /// The color target's blend state for this blend.
    fn attachment(self) -> vk::PipelineColorBlendAttachmentState {
        match self {
            Self::Opaque => vk::PipelineColorBlendAttachmentState::default(),
            Self::Alpha => vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .alpha_blend_op(vk::BlendOp::ADD),
            Self::PremultipliedAlpha => vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_DST_ALPHA)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE)
                .alpha_blend_op(vk::BlendOp::ADD),
            Self::Through => vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::SRC_ALPHA)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ZERO)
                .dst_alpha_blend_factor(vk::BlendFactor::SRC_ALPHA)
                .alpha_blend_op(vk::BlendOp::ADD),
            Self::Multiply => vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ZERO)
                .dst_color_blend_factor(vk::BlendFactor::SRC_COLOR)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ZERO)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE)
                .alpha_blend_op(vk::BlendOp::ADD),
            // MAX ignores the factors.
            Self::Summed => vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE)
                .alpha_blend_op(vk::BlendOp::MAX),
            Self::Added => vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE)
                .alpha_blend_op(vk::BlendOp::ADD),
        }
        .color_write_mask(vk::ColorComponentFlags::RGBA)
    }
}

/// Which of a mesh's triangles draw, by how their corners wind on screen.
///
/// Vulkan measures winding in framebuffer coordinates, whose Y points down, and flips the area's
/// sign. So Vulkan's counterclockwise is counterclockwise as seen. The renderer's cameras show the
/// world upright. At any setting, a fragment shader's front face, `SV_IsFrontFace`, is a triangle
/// that winds counterclockwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Faces {
    /// All of them: what a pass starts drawing.
    Both,
    /// Triangles winding counterclockwise. These are the fronts of a mesh whose fronts wind
    /// counterclockwise seen from in front, as glTF's do, drawn with a transform that doesn't
    /// mirror it.
    CounterClockwise,
    /// Triangles winding clockwise: such a mesh's fronts drawn with a mirroring transform.
    Clockwise,
}

impl Faces {
    /// The cull mode and front face that draw them.
    pub(crate) fn state(self) -> (vk::CullModeFlags, vk::FrontFace) {
        match self {
            Self::Both => (vk::CullModeFlags::NONE, vk::FrontFace::COUNTER_CLOCKWISE),
            Self::CounterClockwise => (vk::CullModeFlags::BACK, vk::FrontFace::COUNTER_CLOCKWISE),
            Self::Clockwise => (vk::CullModeFlags::FRONT, vk::FrontFace::COUNTER_CLOCKWISE),
        }
    }
}

/// What a graphics pipeline is made from.
///
/// It draws triangle lists. Its viewport, scissor and [`Faces`] are set as it draws, and a pass
/// starts with both faces. Where its targets have depth, it tests depth: it draws only where it's
/// as near as what was drawn there, or nearer. Depth runs from 1 at the near plane to 0 far away,
/// as the renderer's cameras project it.
pub struct GraphicsDesc<'a> {
    /// The debug name.
    pub name: &'a str,
    /// A SPIR-V module that slangc compiled, holding the entry points except a mesh shader's.
    ///
    /// It's trusted to be valid and to keep to the pipeline layout. It must read only the push
    /// constants set before a draw, use only the device's enabled features, and bind nothing except
    /// the bindless set's textures and samplers. Vulkan checks none of this. Validation does, in
    /// debug builds.
    pub spirv: &'a [u8],
    pub vertex: &'a CStr,
    /// A mesh shader's module, used in place of a vertex shader.
    ///
    /// It holds only `vertex`. Only a device that draws through mesh shaders takes it
    /// ([`Device::mesh_shaders`]). The pipeline draws through
    /// [`Pass::draw_mesh_tasks_indirect`](crate::Pass::draw_mesh_tasks_indirect). It is trusted
    /// like `spirv` is. It is a module of its own, because validation before Vulkan SDK 1.4.328
    /// (Debian 13's, for one) refuses a mesh shader beside a fragment shader in one module. That
    /// validation checked the mesh shader's outputs against every entry point of the module
    /// (SPIRV-Tools #6313).
    pub mesh: Option<&'a [u8]>,
    /// `None` for a pipeline that draws only depth, all of each triangle. A shadow map's opaque
    /// casters are drawn that way.
    pub fragment: Option<&'a CStr>,
    /// The formats of the targets it draws into.
    ///
    /// - Where they have IDs, and if [`ids_write`](Self::ids_write), its fragment shader writes
    ///   them at location 1, as two 32-bit unsigned integers. They replace what's there wherever
    ///   it draws, at any color blend.
    /// - Where they have motion, it binds at location 2 beside IDs, or at location 1 without IDs.
    ///   A pipeline that writes depth, tests equal depth, or has no IDs, writes motion as a float4
    ///   replacing what's there, because the motion belongs to what owns the depth. A pipeline
    ///   beside IDs that neither writes nor equality-tests depth leaves the motion's XYZ as it was,
    ///   and raises its W to the most its fragments return there. So W marks what blended over a
    ///   pixel: TAA trusts that pixel's history less. A fragment returning 0 there changes nothing.
    ///
    /// lavapipe has a quirk once a command buffer has bound a pipeline without color targets.
    /// Every pipeline it binds after writes every target as it writes the color target, by its
    /// blending and write mask. Mesa's `lvp_execute.c` clears `independent_blend_enable` then, and
    /// only a new command buffer sets it again, through Mesa 25.3 at least. So on lavapipe, a
    /// fragment shader that returns nothing at a location its targets have leaves undefined values
    /// in that target, differing from run to run. That holds even for a location the pipeline
    /// doesn't write. Zeros returned there leave a target that blends as it was.
    pub format: Format,
    pub blend: Blend,
    /// Whether it writes its depth where it draws, for later draws to test against. Only a
    /// pipeline whose targets have depth can.
    pub depth_write: bool,
    /// Whether it tests depth with `EQUAL` instead of `GREATER_OR_EQUAL`, for passes drawing over
    /// a depth prepass. Only a pipeline whose targets have depth can, and never beside
    /// [`depth_write`](Self::depth_write).
    pub depth_equal: bool,
    /// Whether it writes its IDs where it draws. Only a pipeline whose targets have IDs can.
    ///
    /// A pipeline that doesn't leaves the IDs under what it draws, so a pick there finds what's
    /// under it. A draw only for seeing by does this, such as the engine's grid.
    pub ids_write: bool,
    /// Slope-scaled depth bias. 0 for none.
    ///
    /// It is how far each fragment's depth goes back from the near plane, in multiples of the most
    /// its triangle's depth changes across a pixel. It keeps a shadow map's depths behind surfaces
    /// sloping away from the light, so a surface doesn't shadow itself. Depth runs from 1 at the
    /// near plane, so going back lowers it. So Vulkan's slope factor is this value negated.
    pub depth_bias: f32,
    /// Whether depth nearer than the near plane or farther than the far plane is clamped to that
    /// plane, not clipped.
    ///
    /// Clamping lets a shadow map's casters between the light and its near plane still cast
    /// shadows.
    pub depth_clamp: bool,
    /// Its shaders' specialization constants, by ID from 0, each 32 bits: a `bool`'s as 0 or 1.
    ///
    /// A constant past the slice keeps its shader's default, and one the shaders don't declare is
    /// ignored.
    pub constants: &'a [u32],
}

impl<'a> GraphicsDesc<'a> {
    /// A pipeline `name` of `spirv`'s `vertex_main` and `fragment`, drawing into `format` by
    /// `blend`.
    ///
    /// It writes neither depth nor IDs, and neither biases nor clamps depth, as passes that draw over
    /// their targets do. Its shaders keep their constants' defaults. Struct update syntax sets the
    /// other fields.
    pub const fn new(
        name: &'a str,
        spirv: &'a [u8],
        fragment: &'a CStr,
        format: Format,
        blend: Blend,
    ) -> Self {
        Self {
            name,
            spirv,
            vertex: c"vertex_main",
            mesh: None,
            fragment: Some(fragment),
            format,
            blend,
            depth_write: false,
            depth_equal: false,
            ids_write: false,
            depth_bias: 0.0,
            depth_clamp: false,
            constants: &[],
        }
    }
}

/// A graphics pipeline. Dropping it retires it until the GPU is done with it.
pub struct Pipeline {
    device: Arc<Device>,
    raw: vk::Pipeline,
    format: Format,
    /// Whether its geometry is a mesh shader.
    mesh: bool,
}

impl Pipeline {
    /// Makes a pipeline from `desc`, through the device's pipeline cache if it has one.
    ///
    /// Fails with `gpu.bad_shader` if `desc.spirv` isn't SPIR-V, and with `gpu.vulkan` or
    /// `gpu.out_of_memory` if Vulkan can't make the pipeline.
    ///
    /// # Panics
    ///
    /// - It tests equal depth, writes, biases or clamps depth for targets without it.
    /// - Both `depth_write` and `depth_equal` are set.
    /// - It writes IDs for targets without them.
    /// - It has no fragment shader but its targets have colors.
    /// - It blends into a visibility buffer.
    /// - Its targets have IDs, motion or a lit mask without a color target.
    /// - Its geometry is a mesh shader and the device draws through none.
    pub fn graphics(device: &Arc<Device>, desc: &GraphicsDesc<'_>) -> Result<Self> {
        let _zone = gg_core::zone!();
        let depth = desc.format.has_depth();
        // The locations below follow the color's. Without color, IDs would be at location 0, but
        // shaders write them at 1. No pass draws IDs without color.
        assert!(
            desc.format.has_color() || !desc.format.has_ids(),
            "a pipeline draws IDs only beside a color target, its first"
        );
        assert!(
            desc.format.has_color() || !desc.format.has_motion(),
            "a pipeline draws motion only beside a color target"
        );
        assert!(
            desc.format.has_color() || !desc.format.has_lit(),
            "a pipeline draws a lit mask only beside a color target"
        );
        // Integers don't blend (VUID-VkGraphicsPipelineCreateInfo-renderPass-06062).
        assert!(
            desc.blend == Blend::Opaque || desc.format.color != Format::VISIBILITY.color,
            "a pipeline into a visibility buffer doesn't blend"
        );
        assert!(
            desc.mesh.is_none() || device.mesh_shaders(),
            "a pipeline of a mesh shader is made only on a device that draws through them"
        );
        assert!(
            depth
                || !(desc.depth_write
                    || desc.depth_equal
                    || desc.depth_bias != 0.0
                    || desc.depth_clamp),
            "a pipeline tests equal, writes, biases and clamps depth only for targets that have it"
        );
        assert!(
            !(desc.depth_write && desc.depth_equal),
            "an EQUAL depth pass does not write depth"
        );
        assert!(
            desc.format.has_ids() || !desc.ids_write,
            "a pipeline writes IDs only for targets that have them"
        );
        assert!(
            desc.fragment.is_some() || !desc.format.has_color(),
            "a pipeline without a fragment shader draws depth alone"
        );
        let raw_device = device.raw();
        let module = shader_module(device, desc.name, desc.spirv)?;
        let mesh = match desc.mesh {
            Some(spirv) => match shader_module(device, desc.name, spirv) {
                Ok(mesh) => Some(mesh),
                Err(error) => {
                    // SAFETY: the module is live, and nothing has used it.
                    unsafe { raw_device.destroy_shader_module(module, None) };
                    return Err(error);
                }
            },
            None => None,
        };

        let geometry = if mesh.is_some() {
            vk::ShaderStageFlags::MESH_EXT
        } else {
            vk::ShaderStageFlags::VERTEX
        };
        // Every stage takes every constant. A `bool`'s takes a VkBool32's 32 bits
        // (VUID-VkSpecializationMapEntry-constantID-00776).
        let entries: Vec<_> = (0..desc.constants.len() as u32)
            .map(|id| {
                vk::SpecializationMapEntry::default()
                    .constant_id(id)
                    .offset(id * 4)
                    .size(4)
            })
            .collect();
        let values: &[u8] = bytemuck::cast_slice(desc.constants);
        let constants = vk::SpecializationInfo::default()
            .map_entries(&entries)
            .data(values);
        let stage = |stage, module, entry| {
            let info = vk::PipelineShaderStageCreateInfo::default()
                .stage(stage)
                .module(module)
                .name(entry);
            if entries.is_empty() {
                info
            } else {
                info.specialization_info(&constants)
            }
        };
        let vertex = stage(geometry, mesh.unwrap_or(module), desc.vertex);
        let fragment =
            (desc.fragment).map(|entry| stage(vk::ShaderStageFlags::FRAGMENT, module, entry));
        let stages: Vec<_> = iter::once(vertex).chain(fragment).collect();
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .line_width(1.0)
            .depth_clamp_enable(desc.depth_clamp)
            .depth_bias_enable(desc.depth_bias != 0.0)
            .depth_bias_slope_factor(-desc.depth_bias);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let attachment = desc.blend.attachment();
        // Integers don't blend (VUID-VkGraphicsPipelineCreateInfo-renderPass-06062), so the IDs'
        // state differs from a blended color's. That takes independent blending.
        let ids =
            vk::PipelineColorBlendAttachmentState::default().color_write_mask(if desc.ids_write {
                vk::ColorComponentFlags::R | vk::ColorComponentFlags::G
            } else {
                vk::ColorComponentFlags::empty()
            });
        // Motion is written unblended where depth is written or equality-tested against a prepass,
        // or when no IDs are attached (such as early normals+motion passes testing prepass depth).
        // Beside IDs without depth ownership, motion keeps its XYZ and raises W to the max
        // returned: what blended over the pixel.
        let motion = if desc.depth_write || desc.depth_equal || !desc.format.has_ids() {
            vk::PipelineColorBlendAttachmentState::default()
                .color_write_mask(vk::ColorComponentFlags::RGBA)
        } else {
            vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ZERO)
                .dst_color_blend_factor(vk::BlendFactor::ONE)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE)
                .alpha_blend_op(vk::BlendOp::MAX)
                .color_write_mask(vk::ColorComponentFlags::A)
        };
        // Pack present color targets contiguously in order: color, IDs, motion, lit.
        // The lit mask shares attachment 0's blend state (`attachment`) so lavapipe's cleared
        // `independent_blend_enable` quirk (`GraphicsDesc::format`) produces identical blending.
        let mut attachments = [vk::PipelineColorBlendAttachmentState::default(); 4];
        let mut formats = [vk::Format::UNDEFINED; 4];
        let mut count = 0;
        if desc.format.has_color() {
            attachments[count] = attachment;
            formats[count] = desc.format.color;
            count += 1;
        }
        if desc.format.has_ids() {
            attachments[count] = ids;
            formats[count] = desc.format.ids;
            count += 1;
        }
        if desc.format.has_motion() {
            attachments[count] = motion;
            formats[count] = desc.format.motion;
            count += 1;
        }
        if desc.format.has_lit() {
            attachments[count] = attachment;
            formats[count] = desc.format.lit;
            count += 1;
        }
        let color_blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments[..count]);
        // Equal depth passes too by default, so later draws at one depth go over earlier ones: 2D
        // games stack at one z. Prepassed passes test EQUAL to shade only the nearest surface.
        let compare_op = if desc.depth_equal {
            vk::CompareOp::EQUAL
        } else {
            vk::CompareOp::GREATER_OR_EQUAL
        };
        let depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(depth)
            .depth_write_enable(desc.depth_write)
            .depth_compare_op(compare_op);
        let dynamic_states = [
            vk::DynamicState::VIEWPORT,
            vk::DynamicState::SCISSOR,
            vk::DynamicState::CULL_MODE,
            vk::DynamicState::FRONT_FACE,
        ];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
        let mut rendering = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(&formats[..count])
            .depth_attachment_format(desc.format.depth);
        let mut feedback = vk::PipelineCreationFeedback::default();
        let mut feedback_info = vk::PipelineCreationFeedbackCreateInfo::default()
            .pipeline_creation_feedback(&mut feedback);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport)
            .rasterization_state(&rasterization)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth_stencil)
            .color_blend_state(&color_blend)
            .dynamic_state(&dynamic)
            .layout(device.bindless().pipeline_layout())
            .push_next(&mut rendering)
            .push_next(&mut feedback_info);
        // SAFETY: the modules, the layout and the pipeline cache, if any, are live, and the infos
        // outlive the call. Each constant's entry lies within the constants' data. The modules
        // can go once the pipeline is made. The modules are trusted to have their entry points and
        // keep to the layout, as `GraphicsDesc::spirv` says. The device has depth clamp, which
        // `Candidate::new` checked. For a mesh shader's pipeline, the device has mesh shaders, as
        // asserted. Vulkan ignores the vertex input and input assembly of a pipeline with a mesh
        // shader.
        let made = unsafe {
            let cache = device.raw_pipeline_cache();
            let made = raw_device.create_graphics_pipelines(cache, &[info], None);
            for module in iter::once(module).chain(mesh) {
                raw_device.destroy_shader_module(module, None);
            }
            made
        };
        let raw = made.map_err(|(_, e)| {
            let pipeline = format_args!(
                "pipeline {:?} for {:?}, blending {:?}",
                desc.name, desc.format, desc.blend
            );
            vk_error("vkCreateGraphicsPipelines", pipeline, e)
        })?[0];
        // SAFETY: the pipeline is live.
        unsafe { device.set_name(raw, desc.name) };
        made_note(device, desc.name, feedback);
        Ok(Self {
            device: device.clone(),
            raw,
            format: desc.format,
            mesh: desc.mesh.is_some(),
        })
    }

    pub(crate) fn raw(&self) -> vk::Pipeline {
        self.raw
    }

    /// The handle of the device that made it.
    pub(crate) fn device(&self) -> vk::Device {
        self.device.handle()
    }

    /// The formats of the targets it draws into.
    pub(crate) fn format(&self) -> Format {
        self.format
    }

    /// Whether its geometry is a mesh shader, which draws only through
    /// [`Pass::draw_mesh_tasks_indirect`](crate::Pass::draw_mesh_tasks_indirect).
    pub(crate) fn mesh(&self) -> bool {
        self.mesh
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.device.retire(Retired::Pipeline(self.raw));
    }
}

/// A compute pipeline for a [`Graph`]'s compute passes. Dropping it retires it until the GPU is
/// done with it.
///
/// [`Graph`]: crate::Graph
pub struct ComputePipeline {
    device: Arc<Device>,
    raw: vk::Pipeline,
    /// The byte offsets of the push constants' addresses it writes through, in GPU tests alone.
    writes: &'static [u32],
}

impl ComputePipeline {
    /// Makes a pipeline `name` of the entry point `entry` of `spirv`.
    ///
    /// `spirv` is a SPIR-V module slangc compiled. The pipeline is made through the device's
    /// pipeline cache if it has one. The module is trusted as [`GraphicsDesc::spirv`] says, and
    /// also to write only the bindless set's storage images. Fails like [`Pipeline::graphics`].
    pub fn new(device: &Arc<Device>, name: &str, spirv: &[u8], entry: &CStr) -> Result<Self> {
        let _zone = gg_core::zone!();
        let module = shader_module(device, name, spirv)?;
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(module)
            .name(entry);
        let mut feedback = vk::PipelineCreationFeedback::default();
        let mut feedback_info = vk::PipelineCreationFeedbackCreateInfo::default()
            .pipeline_creation_feedback(&mut feedback);
        let info = vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(device.bindless().pipeline_layout())
            .push_next(&mut feedback_info);
        let raw_device = device.raw();
        // SAFETY: as for a graphics pipeline's, except for the one entry point.
        let made = unsafe {
            let cache = device.raw_pipeline_cache();
            let made = raw_device.create_compute_pipelines(cache, &[info], None);
            raw_device.destroy_shader_module(module, None);
            made
        };
        let raw = made.map_err(|(_, e)| {
            vk_error(
                "vkCreateComputePipelines",
                format_args!("compute pipeline {name:?} of {entry:?}"),
                e,
            )
        })?[0];
        // SAFETY: the pipeline is live.
        unsafe { device.set_name(raw, name) };
        made_note(device, name, feedback);
        Ok(Self {
            device: device.clone(),
            raw,
            writes: crate::kernels::checked_writes(spirv, entry),
        })
    }

    pub(crate) fn raw(&self) -> vk::Pipeline {
        self.raw
    }

    pub(crate) fn writes(&self) -> &'static [u32] {
        self.writes
    }

    /// The handle of the device that made it.
    pub(crate) fn device(&self) -> vk::Device {
        self.device.handle()
    }
}

impl Drop for ComputePipeline {
    fn drop(&mut self) {
        self.device.retire(Retired::Pipeline(self.raw));
    }
}

/// A shader module of `spirv`, named for pipeline `name`.
///
/// Fails with `gpu.bad_shader` if `spirv` isn't SPIR-V.
fn shader_module(device: &Device, name: &str, spirv: &[u8]) -> Result<vk::ShaderModule> {
    let code = ash::util::read_spv(&mut Cursor::new(spirv)).map_err(|error| {
        Error::new(
            codes::GPU_BAD_SHADER,
            format!("the shaders of pipeline {name:?} aren't SPIR-V"),
        )
        .with_source(error)
    })?;
    let module_info = vk::ShaderModuleCreateInfo::default().code(&code);
    // SAFETY: the device is live, and the code is a whole number of words starting with SPIR-V's
    // magic number, which `read_spv` checked. The module is trusted to be valid SPIR-V, as
    // `GraphicsDesc::spirv` says.
    let module =
        unsafe { device.raw().create_shader_module(&module_info, None) }.map_err(vk_failed(
            "vkCreateShaderModule",
            format_args!("the shaders of pipeline {name:?}"),
        ))?;
    // SAFETY: the module is live.
    unsafe { device.set_name(module, name) };
    Ok(module)
}

/// Logs that pipeline `name` was made: the driver's time, and whether the pipeline cache held it.
/// Tells `device` if it didn't, unless it was made before there was a cache, as Metal's trial is.
fn made_note(device: &Device, name: &str, feedback: vk::PipelineCreationFeedback) {
    let flags = feedback.flags;
    let cache_hit =
        flags.contains(vk::PipelineCreationFeedbackFlags::APPLICATION_PIPELINE_CACHE_HIT);
    if !cache_hit && device.has_pipeline_cache() {
        device.pipeline_cache_missed();
    }
    debug!(
        pipeline = name,
        us = flags
            .contains(vk::PipelineCreationFeedbackFlags::VALID)
            .then_some(feedback.duration / 1000),
        cache_hit,
        "Pipeline made"
    );
}
