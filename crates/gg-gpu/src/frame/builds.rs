//! Acceleration structures built before a frame's passes, and builds, compactions and updates
//! recorded in build passes.

use std::ops::Range;
use std::slice;
use std::sync::Arc;

use ash::vk;
use gg_core::Result;

use super::graph::{BufferUse, PassId, PassKind};
use super::{Frame, Frames, MAX_COMPACTION_QUERIES};
use crate::accel::{
    Blas, Built, DynamicBlas, GraphTriangles, Micromap, Opacity, Scratch, Structure, TlasInstance,
    Triangles, TrianglesInput,
};
use crate::{Device, GpuBuffer, Tlas, vk_failed};

/// What reads the structures frames build: compute shaders' ray queries.
const TRACERS: vk::PipelineStageFlags2 = vk::PipelineStageFlags2::COMPUTE_SHADER;

/// Flags for static BLAS builds: fast tracing and eligible for compaction.
const STATIC_BLAS_FLAGS: vk::BuildAccelerationStructureFlagsKHR =
    vk::BuildAccelerationStructureFlagsKHR::from_raw(
        vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE.as_raw()
            | vk::BuildAccelerationStructureFlagsKHR::ALLOW_COMPACTION.as_raw(),
    );

/// Flags for [`DynamicBlas`] builds and updates: fast builds and in-place updates.
const DYNAMIC_BLAS_FLAGS: vk::BuildAccelerationStructureFlagsKHR =
    vk::BuildAccelerationStructureFlagsKHR::from_raw(
        vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_BUILD.as_raw()
            | vk::BuildAccelerationStructureFlagsKHR::ALLOW_UPDATE.as_raw(),
    );

/// Flags for [`Tlas`] builds and updates: fast tracing and in-place updates.
const TLAS_FLAGS: vk::BuildAccelerationStructureFlagsKHR =
    vk::BuildAccelerationStructureFlagsKHR::from_raw(
        vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE.as_raw()
            | vk::BuildAccelerationStructureFlagsKHR::ALLOW_UPDATE.as_raw(),
    );

impl<'a> Frame<'a> {
    /// Builds a BLAS of `triangles` before the frame's passes, so the passes' shaders find it.
    ///
    /// Built with `PREFER_FAST_TRACE | ALLOW_COMPACTION`, so its compacted size may be queried
    /// ([`Frame::query_compacted_size`]) and compacted ([`Build::compact_blas`]).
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
        self.needs_query_barrier = true;
        Ok(Blas {
            structure,
            _micromap: None,
            compactable: true,
        })
    }

    /// Queries the compacted byte size of `blas` before the frame's passes, tagged with `tag`.
    ///
    /// Returns `Ok(true)` if recorded, or `Ok(false)` if this frame has already recorded
    /// [`MAX_COMPACTION_QUERIES`] queries. The result arrives two frames later through
    /// [`Frame::compacted_sizes`].
    ///
    /// # Panics
    ///
    /// - The device has no ray queries, a forgotten pass is open, or a pass has begun.
    /// - Another device made `blas`, or `blas` was already compacted.
    pub fn query_compacted_size(&mut self, blas: &Blas, tag: u64) -> Result<bool> {
        let commands = self.before_passes();
        let slot = self.slot;
        // SAFETY: the commands are recording before passes, on the graphics queue, outside a
        // render pass.
        unsafe {
            record_compaction_query(
                self.frames,
                slot,
                commands,
                blas,
                tag,
                &mut self.needs_query_barrier,
            )
        }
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
        // SAFETY: the commands are recording before passes, on the graphics queue, outside a
        // render pass.
        unsafe { record_tlas(&device, commands, tlas, instances, first, count, false) }?;
        self.built = true;
        self.needs_query_barrier = true;
        Ok(())
    }

    /// Refits `tlas` in place over the `count` [`TlasInstance`]s from byte `first` of `instances`,
    /// falling back to a full build when `tlas` wasn't built for `count` or `count` is 0.
    ///
    /// # Panics
    ///
    /// As [`Frame::build_tlas`].
    pub fn update_tlas(
        &mut self,
        tlas: &mut Tlas,
        instances: &GpuBuffer,
        first: u64,
        count: u32,
    ) -> Result<()> {
        let commands = self.before_passes();
        let device = self.frames.device.clone();
        // SAFETY: the commands are recording before passes, on the graphics queue, outside a
        // render pass.
        unsafe { record_tlas(&device, commands, tlas, instances, first, count, true) }?;
        self.built = true;
        self.needs_query_barrier = true;
        Ok(())
    }

    /// Makes what the frame built visible to ray queries and build passes of this and later frames.
    ///
    /// It acts only if a build has been recorded. It runs before the first pass, or as the frame
    /// is submitted if the frame has no pass.
    pub(super) fn finish_builds(&mut self) {
        if !self.built {
            return;
        }
        self.built = false;
        self.needs_query_barrier = false;
        // A pass on the compute queue waits for the batch the builds are in.
        self.frames.buffers_written = true;
        let after = vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
            .src_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR)
            .dst_stage_mask(TRACERS | vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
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
    /// - The device has no ray queries.
    /// - A forgotten pass is still open.
    /// - `pass` isn't the graph's next, or doesn't build.
    pub fn build(&mut self, pass: PassId) -> Build<'_, 'a> {
        assert!(
            self.frames.device.ray_query(),
            "only a device with ray queries builds acceleration structures"
        );
        let decl = self.take_pass(pass, PassKind::Build);
        self.open_pass(pass);
        // A pass is open until it's dropped, whatever it records.
        self.rendering = true;
        Build {
            frame: self,
            buffer_uses: decl.buffer_uses.clone(),
            pass,
            wrote_as: false,
            needs_query_barrier: false,
            waited: false,
        }
    }
}

/// Building, compacting and updating acceleration structures in a frame's pass, which ends when
/// it's dropped. A forgotten pass stays open, which the frame's next call catches.
pub struct Build<'p, 'a> {
    frame: &'p mut Frame<'a>,
    /// Its buffer uses, in its graph's.
    buffer_uses: Range<usize>,
    pass: PassId,
    /// Whether this pass recorded any acceleration structure build, update or copy, so dropping it
    /// must make those writes visible to ray queries and later builds.
    wrote_as: bool,
    /// Whether an acceleration structure write earlier in this pass needs a barrier before a
    /// compaction query or copy reads it.
    needs_query_barrier: bool,
    /// Whether [`DynamicBlas`]es built in place already wait for earlier traces and builds: one
    /// barrier serves them all, so they overlap. It doesn't serve one this pass built before, nor
    /// those a TLAS has read since.
    waited: bool,
}

impl Build<'_, '_> {
    /// Builds a micromap from `opacity`, then a BLAS of `triangles` over it, each triangle taking
    /// the micromap's triangle its index says. The BLAS keeps the micromap. Built with
    /// `PREFER_FAST_TRACE | ALLOW_COMPACTION`, so it may be queried and compacted. Its instances
    /// mustn't be [`TlasInstance::OPAQUE`], which would take unknown states as opaque.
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
        self.check_build_read(buffer);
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
        // is the graph's, which retires until then, holds the states and triangles the build
        // reads, both at multiples of 256, as `Opacity` lays them out and its buffers start, and
        // the pass's barrier made its writes visible to the builds.
        unsafe {
            device.begin_label(commands, c"build micromap");
            (functions.fp().cmd_build_micromaps_ext)(commands, 1, &info);
            device.end_label(commands);
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&built)),
            );
        }
        // `NONE_KHR` maps triangle `i` directly to micromap triangle `i` with no index buffer.
        let mut over = vk::AccelerationStructureTrianglesOpacityMicromapEXT::default()
            .index_type(vk::IndexType::NONE_KHR)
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
        self.wrote_as = true;
        self.needs_query_barrier = true;
        Ok(Blas {
            structure,
            _micromap: Some(Arc::new(micromap)),
            compactable: true,
        })
    }

    /// Queries the compacted byte size of `blas`, tagged with `tag`.
    ///
    /// Returns `Ok(true)` if recorded, or `Ok(false)` if this frame has already recorded
    /// [`MAX_COMPACTION_QUERIES`] queries. The result arrives two frames later through
    /// [`Frame::compacted_sizes`].
    ///
    /// # Panics
    ///
    /// - The device has no ray queries.
    /// - Another device made `blas`, or `blas` was already compacted.
    pub fn query_compacted_size(&mut self, blas: &Blas, tag: u64) -> Result<bool> {
        let commands = self.frame.commands();
        let slot = self.frame.slot;
        // SAFETY: the commands are recording inside the build pass, on the graphics queue, outside
        // a render pass.
        unsafe {
            record_compaction_query(
                self.frame.frames,
                slot,
                commands,
                blas,
                tag,
                &mut self.needs_query_barrier,
            )
        }
    }

    /// Compacts `src` into a new BLAS of `compacted_size` bytes, named `name`.
    ///
    /// `compacted_size` must be at least the byte size reported for `src` by
    /// [`Frame::compacted_sizes`]. The compacted BLAS shares any opacity micromap owned by `src`.
    ///
    /// # Panics
    ///
    /// - The device has no ray queries.
    /// - Another device made `src`, `src` was already compacted, or `compacted_size` is 0.
    pub fn compact_blas(&mut self, src: &Blas, compacted_size: u64, name: &str) -> Result<Blas> {
        let device = self.frame.frames.device.clone();
        assert!(
            device.ray_query(),
            "only a device with ray queries compacts acceleration structures"
        );
        device.check_made("a BLAS compacted", src.structure.device());
        assert!(
            src.compactable,
            "only a BLAS built with compaction allowed can be compacted"
        );
        assert!(
            compacted_size > 0,
            "a compacted BLAS has a non-zero size, not 0"
        );
        let structure = Structure::new(
            &device,
            vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL,
            compacted_size,
            name,
        )?;
        let info = vk::CopyAccelerationStructureInfoKHR::default()
            .src(src.structure.raw)
            .dst(structure.raw)
            .mode(vk::CopyAccelerationStructureModeKHR::COMPACT);
        let commands = self.frame.commands();
        // SAFETY: the commands are recording inside the build pass, outside a render pass. `src`
        // was built with `ALLOW_COMPACTION`, and any write to it earlier in this pass is ordered
        // by the barrier below (earlier passes and frames already made AS writes visible to
        // `ACCELERATION_STRUCTURE_BUILD_KHR`). Both `src` and `structure` retire by frames, so
        // they live until this frame finishes. `VK_KHR_ray_tracing_maintenance1` is not enabled,
        // so the copy executes in `ACCELERATION_STRUCTURE_BUILD_KHR`.
        unsafe {
            device.begin_label(commands, c"compact BLAS");
            if self.needs_query_barrier {
                record_as_build_read_barrier(&device, commands);
                self.needs_query_barrier = false;
            }
            device
                .acceleration_structure_fn()
                .cmd_copy_acceleration_structure(commands, &info);
            device.end_label(commands);
        }
        self.wrote_as = true;
        Ok(Blas {
            structure,
            _micromap: src._micromap.clone(),
            compactable: false,
        })
    }

    /// Builds a [`DynamicBlas`] from `triangles`, keeping scratch sized for both rebuilds and
    /// updates.
    ///
    /// Accepts [`Triangles`], [`GraphTriangles`], or [`TrianglesInput`]. When vertices live in a
    /// graph buffer, the build pass must declare that buffer with
    /// [`BuildPass::read_buffer`](crate::BuildPass::read_buffer).
    ///
    /// # Panics
    ///
    /// - The device has no ray queries.
    /// - For graph vertices, the pass doesn't read the vertex buffer.
    /// - Another device made a buffer, or frames haven't taken a [`GpuBuffer`] for drawing.
    /// - There's no vertex or triangle, or ranges reach past their buffers.
    /// - The first vertex isn't on a 2-byte boundary, or the first index on a 4-byte one.
    pub fn build_dynamic_blas<'b>(
        &mut self,
        triangles: impl Into<TrianglesInput<'b>>,
        name: &str,
    ) -> Result<DynamicBlas> {
        let device = self.frame.frames.device.clone();
        let (geometry, vertices, count, opaque) = self.triangles_input_data(triangles.into());
        let ty = vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL;
        let info = build_info(ty, DYNAMIC_BLAS_FLAGS, &geometry);
        let sizes = build_sizes(&device, &info, count);
        let structure = Structure::new(&device, ty, sizes.acceleration_structure_size, name)?;
        let scratch_size = sizes.build_scratch_size.max(sizes.update_scratch_size);
        let scratch = Scratch::new(&device, scratch_size, name)?;
        let info = info.dst_acceleration_structure(structure.raw).scratch_data(
            vk::DeviceOrHostAddressKHR {
                device_address: scratch.address,
            },
        );
        let commands = self.frame.commands();
        // SAFETY: the commands are recording inside the build pass, outside a render pass.
        // `structure` and `scratch` are new and retire by frames; vertex and index ranges fit,
        // retire by frames, and their writes are visible to acceleration structure builds (via the
        // pass's barrier for a graph buffer or `buffer_readers` for a `GpuBuffer`).
        unsafe {
            device.begin_label(commands, c"build dynamic BLAS");
            record_build(&device, commands, &info, count);
            device.end_label(commands);
        }
        self.wrote_as = true;
        self.needs_query_barrier = true;
        Ok(DynamicBlas {
            structure,
            scratch,
            vertices,
            triangles: count,
            opaque,
            built_in: (self.frame.number(), self.pass),
        })
    }

    /// Rebuilds `blas` from scratch in place with zero allocations.
    ///
    /// It may overlap the pass's builds of other BLASes on the GPU.
    ///
    /// # Panics
    ///
    /// - As [`Build::build_dynamic_blas`].
    /// - Another device made `blas`, or `triangles`' vertex count, triangle count or opacity
    ///   differs from `blas`.
    pub fn rebuild_dynamic_blas<'b>(
        &mut self,
        blas: &mut DynamicBlas,
        triangles: impl Into<TrianglesInput<'b>>,
    ) {
        self.record_dynamic_blas(blas, triangles.into(), false);
    }

    /// Refits `blas` in place (`MODE_UPDATE`) with zero allocations.
    ///
    /// It may overlap the pass's builds of other BLASes on the GPU.
    ///
    /// # Panics
    ///
    /// - As [`Build::build_dynamic_blas`].
    /// - Another device made `blas`, or `triangles`' vertex count, triangle count or opacity
    ///   differs from `blas`.
    pub fn update_dynamic_blas<'b>(
        &mut self,
        blas: &mut DynamicBlas,
        triangles: impl Into<TrianglesInput<'b>>,
    ) {
        self.record_dynamic_blas(blas, triangles.into(), true);
    }

    /// Builds `tlas` over the `count` [`TlasInstance`]s from byte `first` of `instances` inside
    /// this build pass.
    ///
    /// # Panics
    ///
    /// - The device has no ray queries.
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
        let device = self.frame.frames.device.clone();
        let commands = self.frame.commands();
        // SAFETY: the commands are recording inside the build pass, on the graphics queue, outside
        // a render pass.
        unsafe { record_tlas(&device, commands, tlas, instances, first, count, false) }?;
        self.wrote_as = true;
        self.needs_query_barrier = true;
        self.waited = false;
        Ok(())
    }

    /// Refits `tlas` in place inside this build pass, falling back to a full build when `tlas`
    /// wasn't built for `count` or `count` is 0.
    ///
    /// # Panics
    ///
    /// As [`Build::build_tlas`].
    pub fn update_tlas(
        &mut self,
        tlas: &mut Tlas,
        instances: &GpuBuffer,
        first: u64,
        count: u32,
    ) -> Result<()> {
        let device = self.frame.frames.device.clone();
        let commands = self.frame.commands();
        // SAFETY: the commands are recording inside the build pass, on the graphics queue, outside
        // a render pass.
        unsafe { record_tlas(&device, commands, tlas, instances, first, count, true) }?;
        self.wrote_as = true;
        self.needs_query_barrier = true;
        self.waited = false;
        Ok(())
    }

    fn record_dynamic_blas(
        &mut self,
        blas: &mut DynamicBlas,
        triangles: TrianglesInput<'_>,
        update: bool,
    ) {
        let device = self.frame.frames.device.clone();
        let (geometry, vertex_count, count, opaque) = self.triangles_input_data(triangles);
        device.check_made("a dynamic BLAS", blas.structure.device());
        assert_eq!(
            (vertex_count, count, opaque),
            (blas.vertices, blas.triangles, blas.opaque),
            "a dynamic BLAS built for {} vertices, {} triangles (opaque: {}) can't be {} with \
             {vertex_count} vertices, {count} triangles (opaque: {opaque})",
            blas.vertices,
            blas.triangles,
            blas.opaque,
            if update { "updated" } else { "rebuilt" },
        );
        let ty = vk::AccelerationStructureTypeKHR::BOTTOM_LEVEL;
        let mut info = build_info(ty, DYNAMIC_BLAS_FLAGS, &geometry)
            .dst_acceleration_structure(blas.structure.raw)
            .scratch_data(vk::DeviceOrHostAddressKHR {
                device_address: blas.scratch.address,
            });
        let label = if update {
            info = info
                .mode(vk::BuildAccelerationStructureModeKHR::UPDATE)
                .src_acceleration_structure(blas.structure.raw);
            c"update dynamic BLAS"
        } else {
            c"rebuild dynamic BLAS"
        };
        let built_in = (self.frame.number(), self.pass);
        let waits = !self.waited || blas.built_in == built_in;
        blas.built_in = built_in;
        self.waited = true;
        let commands = self.frame.commands();
        // SAFETY: the commands are recording inside the build pass, outside a render pass. The
        // pass's barrier, recorded here or by a build in place before this one, orders this build
        // or update after what used `blas` or its scratch: earlier frames' traces and builds, and
        // this pass's own builds of `blas` or of a TLAS. `blas`'s structure and scratch were sized
        // for these exact vertex count, triangle count and flags, and retire by frames. Vertex and
        // index ranges fit, retire by frames, and their writes are visible to builds.
        unsafe {
            device.begin_label(commands, label);
            if waits {
                record_as_pre_barrier(&device, commands);
            }
            record_build(&device, commands, &info, count);
            device.end_label(commands);
        }
        self.wrote_as = true;
        self.needs_query_barrier = true;
    }

    fn check_build_read(&self, buffer: super::graph::BufferId) {
        let uses = &self.frame.graph.buffer_uses[self.buffer_uses.clone()];
        assert!(
            uses.contains(&(buffer, BufferUse::BuildRead)),
            "a pass builds only from the buffers it was added reading, and not buffer {}",
            buffer.0
        );
    }

    fn triangles_input_data(
        &self,
        input: TrianglesInput<'_>,
    ) -> (
        vk::AccelerationStructureGeometryKHR<'static>,
        u32,
        u32,
        bool,
    ) {
        let device = &self.frame.frames.device;
        let (data, vertex_count, triangles, opaque) = match input {
            TrianglesInput::Buffer(tris) => {
                let data = triangles_data(device, &tris);
                (data, tris.vertex_count, tris.triangles, tris.opaque)
            }
            TrianglesInput::Graph(GraphTriangles {
                vertices,
                first_vertex,
                vertex_stride,
                vertex_count,
                indices,
                first_index,
                triangles,
                opaque,
            }) => {
                self.check_build_read(vertices);
                let (vertex_address, vertex_size) = self.frame.buffer_parts(vertices);
                let data = triangles_data_from(
                    device,
                    vertex_address,
                    vertex_size,
                    first_vertex,
                    vertex_stride,
                    vertex_count,
                    indices,
                    first_index,
                    triangles,
                );
                (data, vertex_count, triangles, opaque)
            }
        };
        let flags = if opaque {
            vk::GeometryFlagsKHR::OPAQUE
        } else {
            vk::GeometryFlagsKHR::NO_DUPLICATE_ANY_HIT_INVOCATION
        };
        let geometry = vk::AccelerationStructureGeometryKHR::default()
            .geometry_type(vk::GeometryTypeKHR::TRIANGLES)
            .geometry(vk::AccelerationStructureGeometryDataKHR { triangles: data })
            .flags(flags);
        (geometry, vertex_count, triangles, opaque)
    }
}

impl Drop for Build<'_, '_> {
    fn drop(&mut self) {
        if self.wrote_as {
            let after = vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
                .src_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR)
                .dst_stage_mask(TRACERS | vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
                .dst_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR);
            let commands = self.frame.commands();
            let device = &self.frame.frames.device;
            // SAFETY: the commands are recording inside the build pass, outside a render pass.
            unsafe {
                device.raw().cmd_pipeline_barrier2(
                    commands,
                    &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&after)),
                );
            }
        }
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
    assert!(
        vertices.written(),
        "a BLAS is built from buffers frames have taken for drawing"
    );
    triangles_data_from(
        device,
        vertices.address(),
        vertices.size(),
        first_vertex,
        vertex_stride,
        vertex_count,
        indices,
        first_index,
        count,
    )
}

/// Checks vertex/index ranges and builds a triangles geometry descriptor from a vertex buffer
/// address and byte size (either a [`GpuBuffer`] or a graph buffer).
#[allow(clippy::too_many_arguments)]
fn triangles_data_from(
    device: &Device,
    vertex_address: u64,
    vertex_size: u64,
    first_vertex: u64,
    vertex_stride: u64,
    vertex_count: u32,
    indices: &GpuBuffer,
    first_index: u64,
    count: u32,
) -> vk::AccelerationStructureGeometryTrianglesDataKHR<'static> {
    assert!(
        device.ray_query(),
        "only a device with ray queries builds acceleration structures"
    );
    device.check_made("a BLAS's indices", indices.device());
    assert!(
        indices.written(),
        "a BLAS is built from buffers frames have taken for drawing"
    );
    assert!(vertex_count > 0 && count > 0, "a BLAS has a triangle");
    assert!(
        vertex_stride <= u64::from(u32::MAX) && vertex_stride.is_multiple_of(2),
        "a BLAS's vertex stride is a 2-byte multiple up to u32::MAX, not {vertex_stride}"
    );
    let vertices_end = first_vertex.checked_add(8).and_then(|first_end| {
        u64::from(vertex_count - 1)
            .checked_mul(vertex_stride)
            .and_then(|last| last.checked_add(first_end))
    });
    assert!(
        vertices_end.is_some_and(|end| end <= vertex_size),
        "{vertex_count} vertices of {vertex_stride} bytes from {first_vertex} overflow a buffer of \
         {vertex_size}"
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
            device_address: vertex_address + first_vertex,
        })
        .vertex_stride(vertex_stride)
        .max_vertex(vertex_count - 1)
        .index_type(vk::IndexType::UINT32)
        .index_data(vk::DeviceOrHostAddressConstKHR {
            device_address: indices.address() + first_index,
        })
}

/// Orders an in-place acceleration structure build or update after earlier traces and builds.
///
/// # Safety
///
/// `commands` must be recording outside a render pass on a device with ray queries.
unsafe fn record_as_pre_barrier(device: &Device, commands: vk::CommandBuffer) {
    let before = vk::MemoryBarrier2::default()
        .src_stage_mask(TRACERS | vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
        .src_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR)
        .dst_stage_mask(vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
        .dst_access_mask(
            vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR
                | vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR,
        );
    // SAFETY: the caller guarantees `commands` is recording outside a render pass.
    unsafe {
        device.raw().cmd_pipeline_barrier2(
            commands,
            &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&before)),
        );
    }
}

/// Makes acceleration structure writes visible to compaction queries and copies.
///
/// # Safety
///
/// `commands` must be recording outside a render pass on a device with ray queries.
unsafe fn record_as_build_read_barrier(device: &Device, commands: vk::CommandBuffer) {
    let barrier = vk::MemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
        .src_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR)
        .dst_stage_mask(vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR)
        .dst_access_mask(vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR);
    // SAFETY: the caller guarantees `commands` is recording outside a render pass.
    unsafe {
        device.raw().cmd_pipeline_barrier2(
            commands,
            &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&barrier)),
        );
    }
}

/// Records a compaction size query for `blas` tagged with `tag` into `slot_index`'s pool.
///
/// Lazily creates and resets the slot's compaction query pool on first use, emits a build-to-read
/// barrier when `*needs_barrier` is set, and returns `Ok(false)` once [`MAX_COMPACTION_QUERIES`]
/// queries have been recorded this frame.
///
/// # Safety
///
/// `commands` must be recording outside a render pass on the graphics queue.
unsafe fn record_compaction_query(
    frames: &mut Frames,
    slot_index: usize,
    commands: vk::CommandBuffer,
    blas: &Blas,
    tag: u64,
    needs_barrier: &mut bool,
) -> Result<bool> {
    let device = &frames.device;
    assert!(
        device.ray_query(),
        "only a device with ray queries queries acceleration structures"
    );
    device.check_made("a BLAS queried for compaction", blas.structure.device());
    assert!(
        blas.compactable,
        "only a BLAS built with compaction allowed can be queried for its compacted size"
    );
    let slot = &mut frames.slots[slot_index];
    if slot.compaction_used as usize >= MAX_COMPACTION_QUERIES {
        return Ok(false);
    }
    if slot.compaction_pool == vk::QueryPool::null() {
        let name = format!("frame {slot_index} compaction queries");
        let info = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::ACCELERATION_STRUCTURE_COMPACTED_SIZE_KHR)
            .query_count(MAX_COMPACTION_QUERIES as u32);
        // SAFETY: the device is live and has acceleration structures.
        let pool = unsafe { device.raw().create_query_pool(&info, None) }.map_err(vk_failed(
            "vkCreateQueryPool",
            format_args!("query pool {name:?}"),
        ))?;
        // SAFETY: the pool is live; the commands are recording outside a render pass, so resetting
        // the freshly created pool makes all queries available to write this frame.
        unsafe {
            device.set_name(pool, &name);
            device
                .raw()
                .cmd_reset_query_pool(commands, pool, 0, MAX_COMPACTION_QUERIES as u32);
        }
        slot.compaction_pool = pool;
    }
    let pool = slot.compaction_pool;
    let query = slot.compaction_used;
    // SAFETY: the caller guarantees `commands` is recording outside a render pass. `blas` was
    // built with `ALLOW_COMPACTION` and retires by frames, so it outlives the command buffer.
    // `query` lies within `pool` and was reset earlier in this frame on the same queue.
    unsafe {
        device.begin_label(commands, c"query compacted BLAS size");
        if *needs_barrier {
            record_as_build_read_barrier(device, commands);
            *needs_barrier = false;
        }
        device
            .acceleration_structure_fn()
            .cmd_write_acceleration_structures_properties(
                commands,
                slice::from_ref(&blas.structure.raw),
                vk::QueryType::ACCELERATION_STRUCTURE_COMPACTED_SIZE_KHR,
                pool,
                query,
            );
        device.end_label(commands);
    }
    slot.compaction_tags.push(tag);
    slot.compaction_used += 1;
    Ok(true)
}

/// Builds or updates `tlas` over `count` [`TlasInstance`]s from byte `first` of `instances`,
/// recorded into `commands`.
///
/// # Safety
///
/// `commands` must be recording outside a render pass on the graphics queue.
unsafe fn record_tlas(
    device: &Arc<Device>,
    commands: vk::CommandBuffer,
    tlas: &mut Tlas,
    instances: &GpuBuffer,
    first: u64,
    count: u32,
    update: bool,
) -> Result<()> {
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
    let info = build_info(ty, TLAS_FLAGS, &geometry);
    let can_update = update
        && tlas
            .built
            .as_ref()
            .is_some_and(|built| count > 0 && count == built.built_count && count <= built.room);
    if !can_update && tlas.built.as_ref().is_none_or(|built| built.room < count) {
        let room = count.max(1).next_power_of_two();
        let sizes = build_sizes(device, &info, room);
        let size = sizes.acceleration_structure_size;
        let structure = Structure::new(device, ty, size, &tlas.name)?;
        let scratch_size = sizes.build_scratch_size.max(sizes.update_scratch_size);
        let scratch = Scratch::new(device, scratch_size, &tlas.name)?;
        // The old structure retires until the frames that traced it have finished.
        tlas.built = Some(Built {
            structure,
            scratch,
            room,
            built_count: 0,
        });
    }
    let built = tlas.built.as_mut().expect("just built");
    let mut info = info
        .dst_acceleration_structure(built.structure.raw)
        .scratch_data(vk::DeviceOrHostAddressKHR {
            device_address: built.scratch.address,
        });
    let label = if can_update {
        info = info
            .mode(vk::BuildAccelerationStructureModeKHR::UPDATE)
            .src_acceleration_structure(built.structure.raw);
        c"update TLAS"
    } else {
        c"build TLAS"
    };
    // SAFETY: the caller guarantees `commands` is recording outside a render pass. `instances`
    // lives until the frame has finished (retires by frames), its range fits, and its writes are
    // visible to builds via `buffer_readers`. The barrier orders the build or update after earlier
    // frames' traces of the TLAS and earlier builds of it, its scratch, and the BLASes it
    // references.
    unsafe {
        device.begin_label(commands, label);
        record_as_pre_barrier(device, commands);
        record_build(device, commands, &info, count);
        device.end_label(commands);
    }
    built.built_count = count;
    Ok(())
}

/// Builds a static BLAS of `geometry`'s `count` triangles, named `name`, into a new structure,
/// recorded into `commands`.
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
    let info = build_info(ty, STATIC_BLAS_FLAGS, geometry);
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

/// A build of a structure of `ty` with `flags` from `geometry`, without its destination and
/// scratch.
fn build_info<'a>(
    ty: vk::AccelerationStructureTypeKHR,
    flags: vk::BuildAccelerationStructureFlagsKHR,
    geometry: &'a vk::AccelerationStructureGeometryKHR<'a>,
) -> vk::AccelerationStructureBuildGeometryInfoKHR<'a> {
    vk::AccelerationStructureBuildGeometryInfoKHR::default()
        .ty(ty)
        .flags(flags)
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
