// The view's nearest glass, for the rays that find what it reflects off the view.
//
// Glass steps its mirror's way through the view's depth first (refraction.slang's `found_shown`),
// which finds nothing behind the camera. `glass_rays_main` lists the pixels of smooth glass that
// shows, for trace.slang's `rt_reflections_main` to trace a mirror ray from each, as it traces
// opaque mirrors' where there's no antialiasing over time. The glass pass then takes what the ray
// found for what the view didn't show (refraction.slang's `with_traced`).
//
// `Push` matches `Push` in src/reflections/glass.rs field for field.

#include "common.slang"

[[vk::binding(0, 0)]] Texture2D<float> depths[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

struct Push {
    // From the view's space, Z ahead, to the world's.
    float4x4 world_from_ahead;
    // The pixels listed, `x | (y << 16)`, and in the last of the dispatch's words, how many.
    uint* listed;
    uint* dispatch_args;
    uint2 size;
    // Bindless textures: the depth of what's opaque, and of the nearest glass.
    uint opaque;
    uint front;
    // Storage slots. `normals` holds the glass's normal in the world and its roughness in alpha,
    // and then, as `rt_reflections_main` reads a mirror's surface, its normal in the view's space.
    // It's 0 where no ray sets out. `reflected` is what the rays find.
    uint normals;
    uint reflected;
    // Which pixels trace: those of even or odd X + Y, 0 or 1, by turns over frames, or all of them,
    // `ALL_PIXELS`.
    uint turn;
    uint _pad;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// Pixels across and down a workgroup: `GROUP` in src/reflections/glass.rs.
static const uint GROUP = 8;
// The roughness from which glass takes no ray: refraction.slang's `TRACED_GLASS_NONE`.
static const float TRACED_GLASS_NONE = 0.3;

static const uint ALL_PIXELS = 2;

groupshared uint listed_count;
groupshared uint listed_base;

// No thread returns early: all of them reach the barriers.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void glass_rays_main(uint3 thread: SV_DispatchThreadID, uint local: SV_GroupIndex) {
    uint2 pixel = thread.xy;
    bool traced = false;
    if (all(pixel < push.size)) {
        uint3 to = uint3(pixel, 0);
        float front = depths[push.front].Load(int3(int2(pixel), 0));
        float4 found = storage[push.normals][to];
        traced = front > 0.0 && front >= depths[push.opaque].Load(int3(int2(pixel), 0))
            && found.a < TRACED_GLASS_NONE && dot(found.xyz, found.xyz) > 0.0
            && (push.turn == ALL_PIXELS || ((pixel.x + pixel.y) & 1) == push.turn);
        float3 normal = traced ? normalize(mul(found.xyz, (float3x3)push.world_from_ahead))
                               : float3(0.0);
        storage[push.normals][to] = float4(normal, 0.0);
        storage[push.reflected][to] = float4(0.0);
    }
    if (local == 0) {
        listed_count = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    uint slot = 0;
    if (traced) {
        InterlockedAdd(listed_count, 1u, slot);
    }
    GroupMemoryBarrierWithGroupSync();
    if (local == 0 && listed_count > 0) {
        InterlockedAdd(push.dispatch_args[3], listed_count, listed_base);
    }
    GroupMemoryBarrierWithGroupSync();
    if (traced) {
        push.listed[listed_base + slot] = pixel.x | (pixel.y << 16u);
    }
}
