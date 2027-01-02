// Metal's side of metal.rs: the driver's shaders rewritten to trace rays, and what they hit.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <objc/runtime.h>

#include <atomic>
#include <string>

// The first of the marks, the addresses that stand for the steps of a ray, a word each. They match
// `metal_begin` and the functions after it in gg-renderer's shaders/trace.slang: words 0 to 8 are
// written with a ray, 9 begins it, 15 commits its candidate, and the rest are read.
static const uint64_t MARKS = 0x6767000000000000ull;
static const uint64_t BEGIN = 9, COMMIT = 15;

static const char *read_of(uint64_t mark) {
    switch (mark) {
    case 10: return "uint(gg_query.next())";
    case 11: return "gg_query.get_candidate_user_instance_id()";
    case 12: return "gg_query.get_candidate_primitive_id()";
    case 13: return "gg_query.get_candidate_triangle_barycentric_coord().x";
    case 14: return "gg_query.get_candidate_triangle_barycentric_coord().y";
    case 16: return "uint(gg_query.get_committed_intersection_type() == "
                    "metal::raytracing::intersection_type::triangle)";
    case 17: return "gg_query.get_committed_user_instance_id()";
    case 18: return "gg_query.get_committed_primitive_id()";
    case 19: return "gg_query.get_committed_triangle_barycentric_coord().x";
    case 20: return "gg_query.get_committed_triangle_barycentric_coord().y";
    case 21: return "gg_query.get_committed_distance()";
    default: return nullptr;
    }
}

// Placed before a kernel that traces. A ray's words are the address of the scene's resource ID, its
// origin, its direction and its reach.
static const char *PRELUDE = R"metal(
#include <metal_raytracing>
struct GGScene { metal::raytracing::instance_acceleration_structure at; };
using GGQuery = metal::raytracing::intersection_query<metal::raytracing::triangle_data,
                                                      metal::raytracing::instancing>;
static inline void gg_begin(thread GGQuery &query, thread const uint *words, uint flags) {
    metal::raytracing::ray ray(
        float3(as_type<float>(words[2]), as_type<float>(words[3]), as_type<float>(words[4])),
        float3(as_type<float>(words[5]), as_type<float>(words[6]), as_type<float>(words[7])),
        0.0f, as_type<float>(words[8]));
    metal::raytracing::intersection_params params;
    params.assume_geometry_type(metal::raytracing::geometry_type::triangle);
    // A front face winds counterclockwise in the engine's right-handed space, clockwise in Metal's.
    params.set_triangle_front_facing_winding(metal::winding::clockwise);
    if ((flags & 1u) != 0u)
        params.set_triangle_cull_mode(metal::raytracing::triangle_cull_mode::back);
    params.accept_any_intersection((flags & 2u) != 0u);
    device const GGScene *scene = (device const GGScene *)as_type<ulong>(uint2(words[0], words[1]));
    query.reset(ray, scene->at, params);
}
)metal";

// `source` with each load and store of a mark as the step it stands for: empty where one isn't
// written as this driver writes them, and `source` itself without any.
//
// A load is `*(volatile device T*)(ulong(Nu))`, and a store `(*(volatile device T*)ulong(Nu)) =
// VALUE;`, where the shader's compiler knew N, and `coherent` may stand for `volatile`.
static std::string traced(const std::string &source) {
    static const std::string ADDRESS = "ulong(", POINTER = " device ";
    std::string out;
    size_t from = 0;
    for (size_t at = 0; (at = source.find(ADDRESS, at)) != std::string::npos; at += ADDRESS.size()) {
        char *end = nullptr;
        uint64_t mark = strtoull(source.c_str() + at + ADDRESS.size(), &end, 10);
        if (mark < MARKS || mark >= MARKS + 4096) continue;
        mark = (mark - MARKS) / 4;
        size_t after = end - source.c_str();
        bool load = source[at - 1] == '(';
        size_t star = at - load - 2, space = source.rfind(POINTER, star);
        if (space == std::string::npos || source.compare(star, 2, "*)")) return {};
        size_t type = space + POINTER.size(), access = source.rfind("*(", space);
        if (access == std::string::npos || access < from) return {};
        if (load) {
            const char *read = read_of(mark);
            if (!read || source.compare(after, 3, "u))")) return {};
            out.append(source, from, access - from);
            out += "as_type<" + source.substr(type, star - type) + ">(" + read + ")";
            from = after + 3;
        } else {
            size_t stop = source.find(";\n", after);
            if (stop == std::string::npos || source.compare(after, 6, "u)) = ")
                || source[access - 1] != '(' || (mark > BEGIN && mark != COMMIT))
                return {};
            std::string value = "as_type<uint>(" + source.substr(after + 6, stop - after - 6) + ")";
            out.append(source, from, access - 1 - from);
            if (mark == COMMIT) out += "gg_query.commit_triangle_intersection()";
            else if (mark == BEGIN) out += "gg_begin(gg_query, gg_words, " + value + ")";
            else out += "gg_words[" + std::to_string(mark) + "] = " + value;
            from = stop;
        }
    }
    if (!from) return source;
    out.append(source, from);
    size_t kernel = out.find("kernel void "), body = out.find("\n{\n", kernel);
    if (body == std::string::npos) return {};
    out.insert(body + 3, "    GGQuery gg_query;\n    uint gg_words[9];\n");
    return out.insert(kernel, PRELUDE);
}

// What this calls of Metal 4, as SDKs before macOS 26's, which CI builds with, have none of it.
@protocol GGLibraryDescriptor <NSObject, NSCopying>
@property(copy) NSString *source;
@end
@protocol GGDriverQueue <NSObject>
@property(readonly) id<MTLDevice> device;
- (void)addResidencySet:(id<MTLResidencySet>)set;
@end
@protocol GGMetal4 <NSObject>
- (id)newCompilerWithDescriptor:(id)descriptor error:(NSError **)error;
- (id)newLibraryWithDescriptor:(id<GGLibraryDescriptor>)descriptor error:(NSError **)error;
- (id<GGDriverQueue>)newMTL4CommandQueue;
@end

// They return what their caller releases, as methods named `new` do.
typedef id<MTLLibrary> (*NewLibrary)(id, SEL, id<GGLibraryDescriptor>, NSError **)
    NS_RETURNS_RETAINED;
typedef id<GGDriverQueue> (*NewQueue)(id, SEL) NS_RETURNS_RETAINED;
static NewLibrary new_library;
static NewQueue new_queue;
static std::atomic<uint32_t> rewritten;
// In a thread's dictionary, the queues the driver has made on it since `gg_metal_watch`, while a
// device opens.
static NSString *const WATCHED = @"gg-gpu's watched queues";

// Leaves its group once the queue it's tied to is gone, in the kernel too.
@interface GGGone : NSObject
@property(strong) dispatch_group_t queues;
@end
@implementation GGGone
- (void)dealloc {
    dispatch_group_leave(self.queues);
}
@end

// The queues of a device's driver.
@interface GGQueues : NSObject
@property(strong) NSMutableArray<id<GGDriverQueue>> *made;
// Entered once for each of them.
@property(strong) dispatch_group_t alive;
@end
@implementation GGQueues
@end

static id<MTLLibrary> NS_RETURNS_RETAINED new_traced_library(id compiler, SEL name,
                                                             id<GGLibraryDescriptor> desc,
                                                             NSError **error) {
    @autoreleasepool {
        if (desc.source) {
            std::string source = desc.source.UTF8String, rays = traced(source);
            // What can't be rewritten can't run, as the marks aren't memory.
            if (rays.empty()) {
                desc = [desc copyWithZone:nil];
                desc.source = @"#error a ray's marks aren't written as Metal's rays replace them";
            } else if (rays != source) {
                desc = [desc copyWithZone:nil];
                desc.source = @(rays.c_str());
                rewritten++;
            }
        }
    }
    return new_library(compiler, name, desc, error);
}

static id<GGDriverQueue> NS_RETURNS_RETAINED new_watched_queue(id gpu, SEL name) {
    @autoreleasepool {
        id<GGDriverQueue> queue = new_queue(gpu, name);
        GGQueues *queues = NSThread.currentThread.threadDictionary[WATCHED];
        if (queue && queues) {
            // An object tied to a queue goes last, after the queue's own `dealloc`.
            GGGone *gone = [GGGone new];
            gone.queues = queues.alive;
            dispatch_group_enter(queues.alive);
            objc_setAssociatedObject(queue, (__bridge void *)WATCHED, gone,
                                     OBJC_ASSOCIATION_RETAIN);
            [queues.made addObject:queue];
        }
        return queue;
    }
}

extern "C" uint32_t gg_metal_rewritten() { return rewritten; }

// Watches for the queues the driver makes on this thread, until `gg_metal_watched`, and gives what
// `gg_metal_gone` takes. Null where this Metal is older than the driver needs.
extern "C" void *gg_metal_watch() {
    @autoreleasepool {
        if (@available(macOS 26.0, *)) {
            static dispatch_once_t once;
            dispatch_once(&once, ^{
                // The driver's device is of this object's class, which Metal keeps to itself. A Mac
                // whose GPU is Apple's has no other.
                Method queue = class_getInstanceMethod(
                    object_getClass(MTLCreateSystemDefaultDevice()), @selector(newMTL4CommandQueue));
                if (!queue) return;
                new_queue = (NewQueue)method_getImplementation(queue);
                method_setImplementation(queue, (IMP)new_watched_queue);
            });
            if (!new_queue) return nullptr;
            GGQueues *queues = [GGQueues new];
            queues.made = [NSMutableArray array];
            queues.alive = dispatch_group_create();
            NSThread.currentThread.threadDictionary[WATCHED] = queues;
            return (__bridge_retained void *)queues;
        }
        return nullptr;
    }
}

// Ends the watch, once the driver's device is made and Metal is open beside it.
extern "C" void gg_metal_watched(void *handle) {
    @autoreleasepool {
        [NSThread.currentThread.threadDictionary removeObjectForKey:WATCHED];
        ((__bridge GGQueues *)handle).made = nil;
    }
}

// Waits until the driver's queues are gone, up to `seconds`, and says whether they are. Call it once
// the driver's device is destroyed.
//
// Metal removes a queue's residency sets on a thread of its own, some time after the driver asks as
// it lets the queue go. A process that ends meanwhile can crash the kernel (macOS 26.6): it takes the
// queue's device away under that thread's call (`IOGPUCommandQueue::set_resource_groups`).
extern "C" bool gg_metal_gone(void *handle, double seconds) {
    @autoreleasepool {
        GGQueues *queues = (__bridge_transfer GGQueues *)handle;
        auto until = dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * NSEC_PER_SEC));
        return dispatch_group_wait(queues.alive, until) == 0;
    }
}

// Has the driver's shaders trace rays from here on. False where the GPU has no hardware for rays, or
// this Metal is older than the driver needs.
extern "C" bool gg_metal_trace() {
    @autoreleasepool {
        if (@available(macOS 26.0, *)) {
            id<MTLDevice> gpu = MTLCreateSystemDefaultDevice();
            if (![gpu supportsFamily:MTLGPUFamilyApple9] || !gpu.supportsRaytracing) return false;
            static dispatch_once_t once;
            dispatch_once(&once, ^{
                // The driver's compilers are of this object's class, which Metal keeps to itself.
                id described = [NSClassFromString(@"MTL4CompilerDescriptor") new];
                id compiler = [(id<GGMetal4>)gpu newCompilerWithDescriptor:described error:nil];
                Method library = class_getInstanceMethod(
                    object_getClass(compiler), @selector(newLibraryWithDescriptor:error:));
                if (!library) return;
                new_library = (NewLibrary)method_getImplementation(library);
                method_setImplementation(library, (IMP)new_traced_library);
            });
            return new_library;
        }
        return false;
    }
}

API_AVAILABLE(macos(26.0))
@interface GGTracer : NSObject
// What the driver's queues keep where shaders reach it, for as long as they last.
@property(strong) id<MTLResidencySet> held;
@property(strong) id<MTLCommandQueue> queue;
// The builds whose end is still to be told.
@property(strong) dispatch_group_t builds;
// A missing timeline signal leaves the queue waiting even after the callbacks return.
@property int32_t signalError;
@end
@implementation GGTracer
@end

// Opens Metal beside the device whose queues `watched` holds. Null without any.
extern "C" void *gg_metal_open(void *watched) {
    @autoreleasepool {
        NSArray<id<GGDriverQueue>> *driver = ((__bridge GGQueues *)watched).made;
        if (@available(macOS 26.0, *)) {
            if (!driver.count) return nullptr;
            GGTracer *tracer = [GGTracer new];
            id<MTLDevice> gpu = driver[0].device;
            auto desc = [MTLResidencySetDescriptor new];
            desc.label = @"What rays hit";
            tracer.held = [gpu newResidencySetWithDescriptor:desc error:nil];
            tracer.queue = [gpu newCommandQueue];
            tracer.queue.label = @"Ray structures";
            tracer.builds = dispatch_group_create();
            if (!tracer.held || !tracer.queue) return nullptr;
            for (id<GGDriverQueue> queue in driver) [queue addResidencySet:tracer.held];
            return (__bridge_retained void *)tracer;
        }
        return nullptr;
    }
}

// A structure of Metal's: it's held where shaders reach it until it goes.
@interface GGStructure : NSObject
@property(strong) id<MTLResidencySet> held;
@property(strong, nonatomic) id<MTLAccelerationStructure> built;
@end
@implementation GGStructure
- (bool)make:(NSUInteger)bytes on:(id<MTLResidencySet>)held as:(NSString *)label {
    _built = [held.device newAccelerationStructureWithSize:bytes];
    if (!_built) return false;
    _built.label = label;
    self.held = held;
    @synchronized(held) {
        [held addAllocation:_built];
    }
    return true;
}
- (void)dealloc {
    if (!_built) return;
    @synchronized(_held) {
        [_held removeAllocation:_built];
        [_held commit];
    }
}
@end

@interface GGTriangles : GGStructure
// What they're built from, until they are.
@property(strong) MTLPrimitiveAccelerationStructureDescriptor *pending;
// As first built, and where the GPU writes how small a copy can be, until `built` is that copy.
@property(strong) id<MTLAccelerationStructure> loose;
@property(strong) id<MTLBuffer> least;
// Their place among the structures that a build of instances reads.
@property NSUInteger index;
@end
@implementation GGTriangles
@end

@interface GGInstances : GGStructure
@property(strong) MTLInstanceAccelerationStructureDescriptor *desc;
@property(strong) id<MTLBuffer> scratch;
@end
@implementation GGInstances
@end

extern "C" void gg_metal_drop(void *handle) {
    @autoreleasepool {
        (void)CFBridgingRelease(handle);
    }
}

// Keeps the index order, so primitive IDs address Vulkan's shading data directly.
extern "C" void *gg_metal_triangles(void *handle, const uint16_t *xyz, size_t vertices,
                                    const uint32_t *indices, size_t count) {
    @autoreleasepool {
        if (@available(macOS 26.0, *)) {
            id<MTLDevice> gpu = ((__bridge GGTracer *)handle).queue.device;
            auto geometry = [MTLAccelerationStructureTriangleGeometryDescriptor descriptor];
            auto options = MTLResourceStorageModeShared;
            if (vertices > gpu.maxBufferLength / 12 || count > gpu.maxBufferLength / 4)
                return nullptr;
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
            // Each triangle a ray tests is met once, as light passing glass and blends needs.
            geometry.allowDuplicateIntersectionFunctionInvocation = NO;
            GGTriangles *triangles = [GGTriangles new];
            triangles.pending = [MTLPrimitiveAccelerationStructureDescriptor descriptor];
            triangles.pending.geometryDescriptors = @[ geometry ];
            return (__bridge_retained void *)triangles;
        }
        return nullptr;
    }
}

using Row = MTLAccelerationStructureUserIDInstanceDescriptor;

// A structure of up to `most` instances.
extern "C" void *gg_metal_instances(void *handle, size_t most) {
    @autoreleasepool {
        if (@available(macOS 26.0, *)) {
            GGTracer *tracer = (__bridge GGTracer *)handle;
            id<MTLDevice> gpu = tracer.queue.device;
            GGInstances *instances = [GGInstances new];
            auto desc = [MTLInstanceAccelerationStructureDescriptor descriptor];
            desc.instanceCount = most;
            desc.instanceDescriptorType = MTLAccelerationStructureInstanceDescriptorTypeUserID;
            desc.instanceDescriptorStride = sizeof(Row);
            desc.instanceDescriptorBuffer =
                [gpu newBufferWithLength:most * sizeof(Row) options:MTLResourceStorageModeShared];
            auto sizes = [gpu accelerationStructureSizesWithDescriptor:desc];
            instances.desc = desc;
            instances.scratch = [gpu newBufferWithLength:sizes.buildScratchBufferSize
                                                 options:MTLResourceStorageModePrivate];
            if (!desc.instanceDescriptorBuffer || !instances.scratch
                || ![instances make:sizes.accelerationStructureSize
                                 on:tracer.held
                                 as:@"Ray instances"])
                return nullptr;
            desc.instanceDescriptorBuffer.label = @"Ray instances' rows";
            instances.scratch.label = @"Ray instances' scratch";
            return (__bridge_retained void *)instances;
        }
        return nullptr;
    }
}

// The resource ID that shaders reach `handle`'s instances by.
extern "C" uint64_t gg_metal_id(void *handle) {
    return ((__bridge GGInstances *)handle).built.gpuResourceID._impl;
}

struct Placement {
    uintptr_t triangles;
    float columns[4][3];
    uint32_t flags;
    uint32_t id;
};

// Each callback leaves the group only after Vulkan has handled its signal.
extern "C" bool gg_metal_settle(void *handle, uint64_t timeout, int32_t *error) {
    if (@available(macOS 26.0, *)) {
        GGTracer *tracer = (__bridge GGTracer *)handle;
        auto until = dispatch_time(DISPATCH_TIME_NOW, (int64_t)timeout);
        if (dispatch_group_wait(tracer.builds, until) != 0) return false;
        *error = tracer.signalError;
    }
    return true;
}

// What a build calls with `context` and whether it went well once the GPU is done, on a thread of
// Metal's. Returns the result of signaling the timeline.
typedef int32_t (*Built)(const void *context, bool well);

static void submit(GGTracer *tracer, id<MTLCommandBuffer> commands, Built built,
                   const void *context) API_AVAILABLE(macos(26.0)) {
    dispatch_group_t builds = tracer.builds;
    dispatch_group_enter(builds);
    [commands addCompletedHandler:^(id<MTLCommandBuffer> done) {
      int32_t error = built(context, done.status == MTLCommandBufferStatusCompleted);
      if (error) tracer.signalError = error;
      dispatch_group_leave(builds);
    }];
    [commands commit];
}

// Submits builds of the triangles that `placements` place and aren't built yet, and calls `built`.
// 0 with no call where all are built, and -1 with none where Metal gives no memory.
extern "C" int gg_metal_build_triangles(void *handle, const Placement *placements, size_t count,
                                        Built built, const void *context) {
    @autoreleasepool {
        if (@available(macOS 26.0, *)) {
            GGTracer *tracer = (__bridge GGTracer *)handle;
            id<MTLDevice> gpu = tracer.queue.device;
            id<MTLCommandBuffer> commands = nil;
            id<MTLAccelerationStructureCommandEncoder> encoder = nil;
            NSMutableArray<GGTriangles *> *begun = [NSMutableArray array];
            for (size_t i = 0; i < count; ++i) {
                GGTriangles *triangles = (__bridge GGTriangles *)(void *)placements[i].triangles;
                if (triangles.built || triangles.loose) continue;
                if (!encoder) {
                    commands = [tracer.queue commandBuffer];
                    commands.label = @"Build ray triangles";
                    encoder = [commands accelerationStructureCommandEncoder];
                    encoder.label = @"Build ray triangles";
                }
                auto sizes = [gpu accelerationStructureSizesWithDescriptor:triangles.pending];
                id<MTLBuffer> scratch = [gpu newBufferWithLength:sizes.buildScratchBufferSize
                                                         options:MTLResourceStorageModePrivate];
                auto loose =
                    [gpu newAccelerationStructureWithSize:sizes.accelerationStructureSize];
                triangles.least = [gpu newBufferWithLength:4 options:MTLResourceStorageModeShared];
                if (!scratch || !loose || !triangles.least) {
                    // Nothing is submitted, so none of them is built.
                    [encoder endEncoding];
                    for (GGTriangles *others in begun) others.loose = nil;
                    return -1;
                }
                loose.label = @"Ray triangles, loose";
                [encoder buildAccelerationStructure:loose
                                         descriptor:triangles.pending
                                      scratchBuffer:scratch
                                scratchBufferOffset:0];
                [encoder writeCompactedAccelerationStructureSize:loose
                                                        toBuffer:triangles.least
                                                          offset:0];
                triangles.loose = loose;
                [begun addObject:triangles];
            }
            if (!encoder) return 0;
            [encoder endEncoding];
            submit(tracer, commands, built, context);
            return 1;
        }
        return -1;
    }
}

// Submits copies of the triangles just built, as small as can be, then a build of `slot`'s
// instances of `placements`, and calls `built`. False with no call where Metal gives no memory.
extern "C" bool gg_metal_build(void *handle, void *slot, const Placement *placements, size_t count,
                               Built built, const void *context) {
    @autoreleasepool {
        if (@available(macOS 26.0, *)) {
            GGTracer *tracer = (__bridge GGTracer *)handle;
            GGInstances *instances = (__bridge GGInstances *)slot;
            id<MTLCommandBuffer> commands = [tracer.queue commandBuffer];
            commands.label = @"Build ray instances";
            id<MTLAccelerationStructureCommandEncoder> encoder = nil;
            NSMutableArray *children = [NSMutableArray array];
            Row *rows = (Row *)instances.desc.instanceDescriptorBuffer.contents;
            for (size_t i = 0; i < count; ++i) {
                GGTriangles *triangles = (__bridge GGTriangles *)(void *)placements[i].triangles;
                if (triangles.loose) {
                    if (!encoder) {
                        encoder = [commands accelerationStructureCommandEncoder];
                        encoder.label = @"Copy ray triangles";
                    }
                    if (![triangles make:*(const uint32_t *)triangles.least.contents
                                      on:tracer.held
                                      as:@"Ray triangles"]) {
                        // Those copied before it are copied all the same.
                        [encoder endEncoding];
                        [commands commit];
                        return false;
                    }
                    [encoder copyAndCompactAccelerationStructure:triangles.loose
                                         toAccelerationStructure:triangles.built];
                    triangles.loose = nil;
                    triangles.least = nil;
                    triangles.pending = nil;
                }
                NSUInteger index = triangles.index;
                if (index >= children.count || children[index] != triangles.built) {
                    triangles.index = index = children.count;
                    [children addObject:triangles.built];
                }
                Row row{};
                row.mask = 0xff;
                row.options = placements[i].flags;
                row.userID = placements[i].id;
                row.accelerationStructureIndex = uint32_t(index);
                for (int c = 0; c < 4; ++c)
                    for (int r = 0; r < 3; ++r)
                        row.transformationMatrix.columns[c].elements[r] =
                            placements[i].columns[c][r];
                rows[i] = row;
            }
            [encoder endEncoding];
            instances.desc.instanceCount = count;
            instances.desc.instancedAccelerationStructures = children;
            encoder = [commands accelerationStructureCommandEncoder];
            encoder.label = @"Build ray instances";
            [encoder buildAccelerationStructure:instances.built
                                     descriptor:instances.desc
                                  scratchBuffer:instances.scratch
                            scratchBufferOffset:0];
            [encoder endEncoding];
            @synchronized(tracer.held) {
                [tracer.held commit];
            }
            submit(tracer, commands, built, context);
            return true;
        }
        return false;
    }
}
