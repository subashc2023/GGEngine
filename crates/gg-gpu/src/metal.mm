// Metal sees only indexed triangles, instances and a batch of rays. Vulkan owns the shared heap.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

@interface GGIntersector : NSObject
@property(strong) id<MTLCommandQueue> queue;
@property(strong) id<MTLComputePipelineState> pipeline;
@end
@implementation GGIntersector
@end

@interface GGTriangles : NSObject
@property(strong) MTLPrimitiveAccelerationStructureDescriptor *pending;
@property(strong) id<MTLAccelerationStructure> blas;
@property NSUInteger index;
@end
@implementation GGTriangles
@end

@interface GGInstances : NSObject
@property(strong) GGIntersector *tracer;
// children retains the objects whose addresses useResources reads in one call per batch.
@property(strong) NSArray<id<MTLAccelerationStructure>> *children;
@property(strong) NSData *resources;
@property(strong) id<MTLAccelerationStructure> tlas;
@end
@implementation GGInstances
@end

// A timed wait lets Rust apply the same watchdog as on Vulkan submissions.
@interface GGSubmission : NSObject
@property(strong) id<MTLCommandBuffer> commands;
@property(strong) dispatch_semaphore_t done;
@end
@implementation GGSubmission
@end

static void *submit(id<MTLCommandBuffer> commands) {
    GGSubmission *work = [GGSubmission new];
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    if (!commands || !work || !done) return nullptr;
    work.commands = commands;
    work.done = done;
    [commands addCompletedHandler:^(id<MTLCommandBuffer>) {
        dispatch_semaphore_signal(done);
    }];
    [commands commit];
    return (__bridge_retained void *)work;
}

extern "C" int gg_metal_wait(void *handle, int64_t ns) {
    @autoreleasepool {
        GGSubmission *work = (__bridge GGSubmission *)handle;
        if (dispatch_semaphore_wait(work.done, dispatch_time(DISPATCH_TIME_NOW, ns))) return 0;
        return work.commands.status == MTLCommandBufferStatusCompleted ? 1 : -1;
    }
}

extern "C" void gg_metal_retain(void *handle) {
    CFRetain(handle);
}

extern "C" void gg_metal_drop(void *handle) {
    @autoreleasepool {
        (void)CFBridgingRelease(handle);
    }
}

extern "C" void *gg_metal_buffer(void *handle, size_t bytes) {
    @autoreleasepool {
        id<MTLHeap> heap = (__bridge id<MTLHeap>)handle;
        if (heap.type != MTLHeapTypePlacement || heap.size < bytes) return nullptr;
        auto options = heap.resourceOptions;
        auto size = [heap.device heapBufferSizeAndAlignWithLength:bytes options:options];
        if (size.size > heap.size) return nullptr;
        id<MTLBuffer> buffer = [heap newBufferWithLength:bytes options:options offset:0];
        buffer.label = @"Shared rays and hits";
        return (__bridge_retained void *)buffer;
    }
}

extern "C" void *gg_metal_open(void *handle) {
    @autoreleasepool {
        id<MTLDevice> gpu = ((__bridge id<MTLBuffer>)handle).device;
        if (![gpu supportsFamily:MTLGPUFamilyApple9] || !gpu.supportsRaytracing) return nullptr;
        GGIntersector *tracer = [GGIntersector new];
        tracer.queue = [gpu newCommandQueue];
        tracer.queue.label = @"Ray intersections";
        // The first uint4 holds dispatch dimensions and count. Each pair of float4s after it
        // holds one ray. Replace its origin with instance, primitive and two barycentric weights.
        NSString *source = @R"metal(
#include <metal_stdlib>
#include <metal_raytracing>
using namespace metal;
using namespace raytracing;

kernel void nearest(device uint4 *batch [[buffer(0)]],
                    instance_acceleration_structure scene [[buffer(1)]],
                    uint2 pos [[thread_position_in_grid]]) {
    uint i = pos.x + pos.y * (4096u * 64u);
    if (i >= batch[0].w) return;
    device uint4 *slot = batch + 1 + i * 2;
    float4 from = as_type<float4>(slot[0]);
    if (from.w == 0.0f) {
        slot[0] = uint4(0xfffffffeu);
        return;
    }
    ray r;
    r.origin = from.xyz;
    r.direction = as_type<float4>(slot[1]).xyz;
    r.min_distance = 0.0f;
    r.max_distance = from.w;
    intersector<triangle_data, instancing> tracer;
    tracer.assume_geometry_type(geometry_type::triangle);
    tracer.force_opacity(forced_opacity::opaque);
    auto hit = tracer.intersect(r, scene);
    if (hit.type == intersection_type::none) {
        slot[0] = uint4(0xffffffffu);
    } else if (hit.distance > 0.0f) {
        slot[0] = uint4(hit.instance_id, hit.primitive_id,
                        as_type<uint2>(hit.triangle_barycentric_coord));
    } else {
        slot[0] = uint4(0xfffffffeu);
    }
}
)metal";
        id<MTLLibrary> library = [gpu newLibraryWithSource:source options:nil error:nil];
        id<MTLFunction> kernel = [library newFunctionWithName:@"nearest"];
        if (!kernel || !tracer.queue) return nullptr;
        tracer.pipeline = [gpu newComputePipelineStateWithFunction:kernel error:nil];
        if (!tracer.pipeline) return nullptr;
        return (__bridge_retained void *)tracer;
    }
}

// Keep the original index order so primitive IDs address Vulkan's shading data directly.
extern "C" void *gg_metal_triangles(void *handle, const uint16_t *xyz, size_t vertices,
                                    const uint32_t *indices, size_t count) {
    @autoreleasepool {
        id<MTLDevice> gpu = ((__bridge GGIntersector *)handle).queue.device;
        auto geometry = [MTLAccelerationStructureTriangleGeometryDescriptor descriptor];
        auto options = MTLResourceStorageModeShared;
        if (vertices > gpu.maxBufferLength / 12 || count > gpu.maxBufferLength / 4) return nullptr;
        geometry.vertexBuffer = [gpu newBufferWithLength:vertices * 12 options:options];
        geometry.indexBuffer = [gpu newBufferWithBytes:indices length:count * 4 options:options];
        if (!geometry.vertexBuffer || !geometry.indexBuffer) return nullptr;
        geometry.vertexBuffer.label = @"Ray positions";
        geometry.indexBuffer.label = @"Ray indices";
        float *out = (float *)geometry.vertexBuffer.contents;
        for (size_t i = 0; i < vertices * 3; ++i) out[i] = xyz[i];
        geometry.vertexFormat = MTLAttributeFormatFloat3;
        geometry.vertexStride = 12;
        geometry.indexType = MTLIndexTypeUInt32;
        geometry.triangleCount = count / 3;
        geometry.opaque = YES;
        GGTriangles *triangles = [GGTriangles new];
        triangles.pending = [MTLPrimitiveAccelerationStructureDescriptor descriptor];
        triangles.pending.geometryDescriptors = @[geometry];
        if (!triangles.pending) return nullptr;
        return (__bridge_retained void *)triangles;
    }
}

static id<MTLAccelerationStructure> build(id<MTLAccelerationStructureCommandEncoder> encoder,
                                          MTLAccelerationStructureDescriptor *desc, NSString *label) {
    if (!encoder || !desc) return nil;
    id<MTLDevice> gpu = encoder.device;
    auto sizes = [gpu accelerationStructureSizesWithDescriptor:desc];
    auto result = [gpu newAccelerationStructureWithSize:sizes.accelerationStructureSize];
    auto scratch = [gpu newBufferWithLength:sizes.buildScratchBufferSize
                                    options:MTLResourceStorageModePrivate];
    if (!result || !scratch) return nil;
    result.label = label;
    scratch.label = @"Ray build scratch";
    [encoder buildAccelerationStructure:result
                             descriptor:desc
                          scratchBuffer:scratch
                    scratchBufferOffset:0];
    return result;
}

struct Placement {
    uintptr_t triangles;
    float columns[4][3];
};

// All newly streamed BLASes share one submission. Its second encoder builds the TLAS.
extern "C" void *gg_metal_instances(void *handle, const Placement *placements, size_t count, void **work) {
    @autoreleasepool {
        GGIntersector *tracer = (__bridge GGIntersector *)handle;
        id<MTLDevice> gpu = tracer.queue.device;
        auto desc = [MTLInstanceAccelerationStructureDescriptor descriptor];
        desc.instanceCount = count;
        using Row = MTLAccelerationStructureInstanceDescriptor;
        if (count > gpu.maxBufferLength / sizeof(Row)) return nullptr;
        desc.instanceDescriptorBuffer = [gpu newBufferWithLength:count * sizeof(Row)
                                                         options:MTLResourceStorageModeShared];
        if (!desc.instanceDescriptorBuffer) return nullptr;
        desc.instanceDescriptorBuffer.label = @"Ray instances";
        auto rows = (Row *)desc.instanceDescriptorBuffer.contents;
        id<MTLCommandBuffer> commands = [tracer.queue commandBuffer];
        commands.label = @"Build ray structures";
        id<MTLAccelerationStructureCommandEncoder> encoder = nil;
        NSMutableArray *children = [NSMutableArray array];
        if (!commands || !children) return nullptr;
        for (size_t i = 0; i < count; ++i) {
            GGTriangles *geometry = (__bridge GGTriangles *)(void *)placements[i].triangles;
            if (!geometry.blas) {
                if (!encoder) {
                    encoder = [commands accelerationStructureCommandEncoder];
                    encoder.label = @"Build ray triangles";
                }
                geometry.blas = build(encoder, geometry.pending, @"Ray triangles");
                geometry.pending = nil;
                if (!geometry.blas) {
                    [encoder endEncoding];
                    return nullptr;
                }
            }
            if (geometry.index >= children.count || children[geometry.index] != geometry.blas) {
                geometry.index = children.count;
                [children addObject:geometry.blas];
            }
            Row row{};
            row.mask = 0xff;
            row.options = MTLAccelerationStructureInstanceOptionOpaque;
            row.accelerationStructureIndex = geometry.index;
            for (int c = 0; c < 4; ++c)
                for (int r = 0; r < 3; ++r)
                    row.transformationMatrix.columns[c].elements[r] = placements[i].columns[c][r];
            rows[i] = row;
        }
        [encoder endEncoding];
        desc.instancedAccelerationStructures = children;
        encoder = [commands accelerationStructureCommandEncoder];
        encoder.label = @"Build ray instances";
        GGInstances *instances = [GGInstances new];
        instances.tracer = tracer;
        instances.children = children;
        auto resources = [NSMutableData dataWithLength:children.count * sizeof(id)];
        if (!resources) {
            [encoder endEncoding];
            return nullptr;
        }
        [children getObjects:(__unsafe_unretained id *)resources.mutableBytes
                       range:NSMakeRange(0, children.count)];
        instances.resources = resources;
        instances.tlas = build(encoder, desc, @"Ray instances");
        [encoder endEncoding];
        if (!instances.tlas) return nullptr;
        *work = submit(commands);
        if (!*work) return nullptr;
        return (__bridge_retained void *)instances;
    }
}

extern "C" void *gg_metal_trace(void *handle, void *rays) {
    @autoreleasepool {
        GGInstances *scene = (__bridge GGInstances *)handle;
        id<MTLBuffer> buffer = (__bridge id<MTLBuffer>)rays;
        id<MTLCommandBuffer> commands = [scene.tracer.queue commandBuffer];
        commands.label = @"Intersect rays";
        id<MTLComputeCommandEncoder> encoder = [commands computeCommandEncoder];
        if (!encoder) return nullptr;
        encoder.label = @"Intersect rays";
        [encoder setComputePipelineState:scene.tracer.pipeline];
        [encoder setBuffer:buffer offset:0 atIndex:0];
        [encoder setAccelerationStructure:scene.tlas atBufferIndex:1];
        [encoder useResources:(const __unsafe_unretained id<MTLResource> *)scene.resources.bytes
                        count:scene.children.count
                        usage:MTLResourceUsageRead];
        [encoder dispatchThreadgroupsWithIndirectBuffer:buffer indirectBufferOffset:0
                                threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
        [encoder endEncoding];
        return submit(commands);
    }
}
