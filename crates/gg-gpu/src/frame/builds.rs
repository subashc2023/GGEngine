//! Acceleration structures built before a frame's passes, and BLASes over opacity micromaps built in
//! build passes, from what earlier passes wrote.

use std::ops::Range;
use std::slice;
use std::sync::Arc;

use ash::vk;
use gg_core::Result;

use super::Frame;
use super::graph::{BufferUse, PassId, PassKind};
use crate::accel::{Blas, Built, Micromap, Opacity, Scratch, Structure, TlasInstance, Triangles};
use crate::{Device, GpuBuffer, Tlas};

/// What reads the structures frames build: compute shaders' ray queries.
const TRACERS: vk::PipelineStageFlags2 = vk::PipelineStageFlags2::COMPUTE_SHADER;

impl<'a> Frame<'a> {
    /// Builds a BLAS of `triangles` before the frame's passes, so the passes' shaders find it.
    ///
    /// # Panics
    ///
    /// - The device has no ray queries, a forgotten pass is open, or a pass has begun.
    /// - Another device made the buffers, or frames haven't taken them for drawing.
    /// - There's no triangle, or the triangles reach past their buffers.
    /// - The first vertex isn't on a 2-byte boundary, or the first index on a 4-byte one.
    pub fn build_blas(&mut self, triangles: &Triangles<'_>, name: &str) -> Result<Blas> {
        let commands = self.before_passes();
        let device = self.frames.device.clone();
        let data = triangles_data(&device, triangles);
        let flags = if triangles.opaque {
            vk::GeometryFlagsKHR::OPAQUE
        } else {
            vk::GeometryFlagsKHR::NO_DUPLICATE_ANY_HIT_INVOCATION
        };
        let geometry = vk::AccelerationStructureGeometryKHR::default()
            .geometry_type(vk::GeometryTypeKHR::TRIANGLES)
            .geometry(vk::AccelerationStructureGeometryDataKHR { triangles: data })
            .flags(flags);
        // SAFETY: the commands are recording outside a pass. The buffers live until the frame has
        // finished, because they retire by frames. Their ranges fit, as checked. What wrote them
        // made its writes visible to builds, because `buffer_readers` has them.
        let structure =
            unsafe { record_blas(&device, commands, &geometry, triangles.triangles, name) }?;
        self.built = true;
        Ok(Blas {
            structure,
            _micromap: None,
        })
    }

    /// Builds `tlas` over the `count` [`TlasInstance`]s from byte `first` of `instances`.
    ///
    /// The build runs before the frame's passes and after earlier frames' traces of `tlas` and
    /// their build passes. It grows the TLAS's room as needed, to the next power of two instances.
    ///
    /// # Panics
    ///
    /// - The device has no ray queries, a forgotten pass is open, or a pass has begun.
    /// - Another device made `tlas` or `instances`, or frames haven't taken `instances` for
    ///   drawing.
    /// - `first` isn't a multiple of 16, or the instances reach past `instances`' end.
    pub fn build_tlas(
        &mut self,
        tlas: &mut Tlas,
        instances: &GpuBuffer,
        first: u64,
        count: u32,
    ) -> Result<()> {
        let commands = self.before_passes();
        let device = self.frames.device.clone();
        assert!(
            device.ray_query(),
            "only a device with ray queries builds acceleration structures"
        );
        device.check_made("a TLAS built", tlas.device.handle());
        device.check_made("a TLAS's instances", instances.device());
        assert!(
            instances.written(),
            "a TLAS is built from instances frames have taken for drawing"
        );
        assert!(
            first.is_multiple_of(16),
            "a TLAS's instances start at a multiple of 16, not {first}"
        );
        let end = (u64::from(count) * size_of::<TlasInstance>() as u64).checked_add(first);
        assert!(
            end.is_some_and(|end| end <= instances.size()),
            "{count} instances from {first} overflow a buffer of {}",
            instances.size()
        );
        let data = vk::AccelerationStructureGeometryInstancesDataKHR::default().data(
            vk::DeviceOrHostAddressConstKHR {
                device_address: instances.address() + first,
            },
        );
        let geometry = vk::AccelerationStructureGeometryKHR::default()
            .geometry_type(vk::GeometryTypeKHR::INSTANCES)
            .geometry(vk::AccelerationStructureGeometryDataKHR { instances: data });
        let ty = vk::AccelerationStructureTypeKHR::TOP_LEVEL;
        let info = build_info(ty, &geometry);
        if tlas.built.as_ref().is_none_or(|built| built.room < count) {
            let room = count.max(1).next_power_of_two();
            let sizes = build_sizes(&device, &info, room);
            let size = sizes.acceleration_structure_size;
            let structure = Structure::new(&device, ty, size, &tlas.name)?;
            let scratch = Scratch::new(&device, sizes.build_scratch_size, &tlas.name)?;
            // The old structure retires until the frames that traced it have finished.
            tlas.built = Some(Built {
                structure,
                scratch,
                room,
            });
        }
        let built = tlas.built.as_ref().expect("just built");
        let info = info
            .dst_acceleration_structure(built.structure.raw)
            .scratch_data(vk::DeviceOrHostAddressKHR {
                device_address: built.scratch.address,
            });
        // The build follows earlier frames' traces of the TLAS and builds into it and its scratch.
        // It also follows the builds of the BLASes the TLAS holds: this frame's, and earlier
        // frames' build passes', on this queue too.
        let before = vk::MemoryBarrier2::default()
            .src_stage_mask(TRACERS | vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
            .src_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR)
            .dst_stage_mask(vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
            .dst_access_mask(
                vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR
                    | vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR,
            );
        // SAFETY: as in `build_blas`. The barrier orders the build after what else used the
        // structure and its scratch.
        unsafe {
            device.begin_label(commands, c"build TLAS");
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&before)),
            );
            record_build(&device, commands, &info, count);
            device.end_label(commands);
        }
        self.built = true;
        Ok(())
    }

    /// Makes what the frame built visible to the ray queries of its passes and of later frames.
    ///
    /// It acts only if a build has been recorded. It runs before the first pass, or as the frame
    /// is submitted if the frame has no pass.
    pub(super) fn finish_builds(&mut self) {
        if !self.built {
            return;
        }
        self.built = false;
        // A pass on the compute queue waits for the batch the builds are in.
        self.frames.buffers_written = true;
        let after = vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
            .src_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR)
            .dst_stage_mask(TRACERS)
            .dst_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR);
        let device = &self.frames.device;
        // SAFETY: the frame's first batch is recording, outside a pass: no pass has begun.
        unsafe {
            device.raw().cmd_pipeline_barrier2(
                self.frames.batch_commands[0],
                &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&after)),
            );
        }
    }

    /// Records `pass`, which must be the graph's next pass to record and build. It ends when it's
    /// dropped.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is still open.
    /// - `pass` isn't the graph's next, or doesn't build.
    pub fn build(&mut self, pass: PassId) -> Build<'_, 'a> {
        let decl = self.take_pass(pass, PassKind::Build);
        self.open_pass(pass);
        // A pass is open until it's dropped, whatever it records.
        self.rendering = true;
        Build {
            frame: self,
            buffer_uses: decl.buffer_uses.clone(),
        }
    }
}

/// Building BLASes over opacity micromaps in a frame's pass, which ends when it's dropped. A
/// forgotten pass stays open, which the frame's next call catches.
pub struct Build<'p, 'a> {
    frame: &'p mut Frame<'a>,
    /// Its buffer uses, in its graph's.
    buffer_uses: Range<usize>,
}

impl Build<'_, '_> {
    /// Builds a micromap from `opacity`, then a BLAS of `triangles` over it, each triangle taking
    /// the micromap's triangle its index says. The BLAS keeps the micromap. Rays find it through
    /// TLASes later frames build. Its instances mustn't be [`TlasInstance::OPAQUE`], which would
    /// take unknown states as opaque.
    ///
    /// # Panics
    ///
    /// - The device has no micromaps.
    /// - The pass doesn't read `opacity.buffer`, or its offset isn't a multiple of 256, or the
    ///   buffer holds fewer than [`Opacity::bytes`] past it.
    /// - `opacity` has another count of triangles, or a level past
    ///   [`Device::most_micromap_level`].
    /// - As [`Frame::build_blas`] for `triangles`, or they're [opaque](Triangles::opaque).
    pub fn blas(
        &mut self,
        triangles: &Triangles<'_>,
        opacity: &Opacity,
        name: &str,
    ) -> Result<Blas> {
        let device = self.frame.frames.device.clone();
        assert!(
            device.micromaps(),
            "only a device with micromaps builds BLASes over them"
        );
        let Opacity {
            buffer,
            offset,
            triangles: count,
            level,
        } = *opacity;
        let uses = &self.frame.graph.buffer_uses[self.buffer_uses.clone()];
        assert!(
            uses.contains(&(buffer, BufferUse::BuildRead)),
            "a pass builds only from the buffers it was added reading, and not buffer {}",
            buffer.0
        );
        let (start, size) = self.frame.buffer_parts(buffer);
        let bytes = Opacity::bytes(count, level);
        assert!(
            offset.is_multiple_of(256) && offset.checked_add(bytes).is_some_and(|end| end <= size),
            "{count} triangles' opacity at level {level} takes {bytes} bytes from {offset}, a \
             multiple of 256, but buffer {} holds {size}",
            buffer.0
        );
        let address = start + offset;
        let most = device.most_micromap_level();
        assert!(
            level <= most,
            "a micromap's level is {most} at most on {}, not {level}",
            device.name()
        );
        assert!(
            count == triangles.triangles && !triangles.opaque,
            "a BLAS over a micromap has its {count} triangles, as candidates, not {} (opaque: {})",
            triangles.triangles,
            triangles.opaque
        );
        let data = triangles_data(&device, triangles);
        let usage = vk::MicromapUsageEXT {
            count,
            subdivision_level: level,
            format: vk::OpacityMicromapFormatEXT::TYPE_4_STATE.as_raw() as u32,
        };
        let info = vk::MicromapBuildInfoEXT::default()
            .ty(vk::MicromapTypeEXT::OPACITY_MICROMAP)
            .flags(vk::BuildMicromapFlagsEXT::PREFER_FAST_TRACE)
            .mode(vk::BuildMicromapModeEXT::BUILD)
            .usage_counts(slice::from_ref(&usage))
            .data(vk::DeviceOrHostAddressConstKHR {
                device_address: address,
            })
            .triangle_array(vk::DeviceOrHostAddressConstKHR {
                device_address: address + Opacity::triangles_at(count, level),
            })
            .triangle_array_stride(8);
        let functions = device.micromap_fn();
        let mut sizes = vk::MicromapBuildSizesInfoEXT::default();
        // SAFETY: the device has micromaps, and the info outlives the call, which reads no
        // addresses.
        unsafe {
            (functions.fp().get_micromap_build_sizes_ext)(
                functions.device(),
                vk::AccelerationStructureBuildTypeKHR::DEVICE,
                &info,
                &mut sizes,
            );
        }
        let micromap = Micromap::new(&device, sizes.micromap_size, name)?;
        // The scratch is dropped once recorded, and it retires until the frame has finished.
        let scratch = Scratch::new(&device, sizes.build_scratch_size, name)?;
        let info = info
            .dst_micromap(micromap.raw)
            .scratch_data(vk::DeviceOrHostAddressKHR {
                device_address: scratch.address,
            });
        // The BLAS's build reads the micromap.
        let built = vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::MICROMAP_BUILD_EXT)
            .src_access_mask(vk::AccessFlags2::MICROMAP_WRITE_EXT)
            .dst_stage_mask(vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
            .dst_access_mask(vk::AccessFlags2::MICROMAP_READ_EXT);
        let commands = self.frame.commands();
        // SAFETY: the commands are recording inside the build pass. The micromap and scratch are
        // new and live until the frame has finished, the micromap as long as the BLAS; the buffer
        // is the graph's, which retires until then, holds the states, triangles and indices the
        // builds read, the first two at multiples of 256, as `Opacity` lays them out and its
        // buffers start, and the pass's barrier made its writes visible to the builds.
        unsafe {
            device.begin_label(commands, c"build micromap");
            (functions.fp().cmd_build_micromaps_ext)(commands, 1, &info);
            device.end_label(commands);
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&built)),
            );
        }
        // Indices, though none (`NONE_KHR`) would take triangle i's own: the Vulkan SDK 1.4.335's
        // validation layer refuses none (VUID-vkCmdBuildAccelerationStructuresKHR-pInfos-10904,
        // its check inverted), which its 1.4.350 fixed.
        let mut over = vk::AccelerationStructureTrianglesOpacityMicromapEXT::default()
            .index_type(vk::IndexType::UINT32)
            .index_buffer(vk::DeviceOrHostAddressConstKHR {
                device_address: address + Opacity::indices_at(count, level),
            })
            .index_stride(4)
            .usage_counts(slice::from_ref(&usage))
            .micromap(micromap.raw);
        let geometry = vk::AccelerationStructureGeometryKHR::default()
            .geometry_type(vk::GeometryTypeKHR::TRIANGLES)
            .geometry(vk::AccelerationStructureGeometryDataKHR {
                triangles: data.push_next(&mut over),
            })
            .flags(vk::GeometryFlagsKHR::NO_DUPLICATE_ANY_HIT_INVOCATION);
        // SAFETY: as in `Frame::build_blas`, inside the pass, after the barrier above.
        let structure = unsafe { record_blas(&device, commands, &geometry, count, name) }?;
        Ok(Blas {
            structure,
            _micromap: Some(micromap),
        })
    }
}

impl Drop for Build<'_, '_> {
    fn drop(&mut self) {
        self.frame.rendering = false;
        self.frame.close_pass();
    }
}

/// What a BLAS's build reads of `triangles`, once checked as [`Frame::build_blas`] says.
fn triangles_data(
    device: &Device,
    triangles: &Triangles<'_>,
) -> vk::AccelerationStructureGeometryTrianglesDataKHR<'static> {
    let Triangles {
        vertices,
        first_vertex,
        vertex_stride,
        vertex_count,
        indices,
        first_index,
        triangles: count,
        opaque: _,
    } = *triangles;
    assert!(
        device.ray_query(),
        "only a device with ray queries builds acceleration structures"
    );
    device.check_made("a BLAS's vertices", vertices.device());
    device.check_made("a BLAS's indices", indices.device());
    assert!(
        vertices.written() && indices.written(),
        "a BLAS is built from buffers frames have taken for drawing"
    );
    assert!(vertex_count > 0 && count > 0, "a BLAS has a triangle");
    let vertices_end = u64::from(vertex_count - 1)
        .checked_mul(vertex_stride)
        .and_then(|last| last.checked_add(first_vertex + 8));
    assert!(
        vertices_end.is_some_and(|end| end <= vertices.size()),
        "{vertex_count} vertices of {vertex_stride} bytes from {first_vertex} overflow a buffer of \
         {}",
        vertices.size()
    );
    let indices_end = (u64::from(count) * 12).checked_add(first_index);
    assert!(
        indices_end.is_some_and(|end| end <= indices.size()),
        "{count} triangles' indices from {first_index} overflow a buffer of {}",
        indices.size()
    );
    assert!(
        first_vertex.is_multiple_of(2) && first_index.is_multiple_of(4),
        "vertices start on a 2-byte boundary and indices on a 4-byte one, not {first_vertex} and \
         {first_index}"
    );
    vk::AccelerationStructureGeometryTrianglesDataKHR::default()
        .vertex_format(vk::Format::R16G16B16A16_UNORM)
        .vertex_data(vk::DeviceOrHostAddressConstKHR {
            device_address: vertices.address() + first_vertex,
        })
        .vertex_stride(vertex_stride)
        .max_vertex(vertex_count - 1)
        .index_type(vk::IndexType::UINT32)
        .index_data(vk::DeviceOrHostAddressConstKHR {
            device_address: indices.address() + first_index,
        })
}

/// Builds a BLAS of `geometry`'s `count` triangles, named `name`, into a new structure, recorded
/// into `commands`.
///
/// # Safety
///
/// `commands` must be recording outside a render pass, and `geometry` must be a valid build whose
/// memory lives until the commands have finished, written where builds see it.
unsafe fn record_blas(
    device: &Arc<Device>,
    commands: vk::CommandBuffer,
    geometry: &vk::AccelerationStructureGeometryKHR<'_>,
    count: u32,
    name: &str,
) -> Result<Structure> {
    let ty = vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL;
    let info = build_info(ty, geometry);
    let sizes = build_sizes(device, &info, count);
    let structure = Structure::new(device, ty, sizes.acceleration_structure_size, name)?;
    // The scratch is dropped once recorded, and it retires until the frame has finished.
    let scratch = Scratch::new(device, sizes.build_scratch_size, name)?;
    let info =
        info.dst_acceleration_structure(structure.raw)
            .scratch_data(vk::DeviceOrHostAddressKHR {
                device_address: scratch.address,
            });
    // SAFETY: the caller guarantees the commands and geometry. The structure and scratch are new,
    // and live until the frame has finished, because they retire by frames.
    unsafe {
        device.begin_label(commands, c"build BLAS");
        record_build(device, commands, &info, count);
        device.end_label(commands);
    }
    Ok(structure)
}

/// A build of a structure of `ty` from `geometry`, without its destination and scratch.
fn build_info<'a>(
    ty: vk::AccelerationStructureTypeKHR,
    geometry: &'a vk::AccelerationStructureGeometryKHR<'a>,
) -> vk::AccelerationStructureBuildGeometryInfoKHR<'a> {
    vk::AccelerationStructureBuildGeometryInfoKHR::default()
        .ty(ty)
        .flags(vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE)
        .mode(vk::BuildAccelerationStructureModeKHR::BUILD)
        .geometries(slice::from_ref(geometry))
}

/// The sizes of the structure and scratch that `info`'s builds of up to `count` primitives need.
fn build_sizes(
    device: &Device,
    info: &vk::AccelerationStructureBuildGeometryInfoKHR<'_>,
    count: u32,
) -> vk::AccelerationStructureBuildSizesInfoKHR<'static> {
    let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
    // SAFETY: the device has acceleration structures. `info` has one geometry, and a count is
    // given for that geometry. The query reads no addresses.
    unsafe {
        device
            .acceleration_structure_fn()
            .get_acceleration_structure_build_sizes(
                vk::AccelerationStructureBuildTypeKHR::DEVICE,
                info,
                &[count],
                &mut sizes,
            );
    }
    sizes
}

/// Records the build `info` makes of its one geometry's `count` primitives.
///
/// # Safety
///
/// `commands` must be recording outside a render pass, and `info` must be a valid build whose
/// memory lives until the commands have finished.
unsafe fn record_build(
    device: &Device,
    commands: vk::CommandBuffer,
    info: &vk::AccelerationStructureBuildGeometryInfoKHR<'_>,
    count: u32,
) {
    let range = vk::AccelerationStructureBuildRangeInfoKHR {
        primitive_count: count,
        ..Default::default()
    };
    let ranges = [&raw const range];
    // SAFETY: the caller guarantees the build. There is one info, with one geometry and its one
    // range. ash's wrapper isn't used because it would allocate.
    unsafe {
        (device
            .acceleration_structure_fn()
            .fp()
            .cmd_build_acceleration_structures_khr)(commands, 1, info, ranges.as_ptr());
    }
}
