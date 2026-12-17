// What's behind glass that bends light: the view as drawn before it, for refraction.slang's rays to
// find. Its colors come in levels, each half the last, which blur what rough glass lets through.
//
// Passes, a texel a thread:
// - `copy_main`: the first level, the view's colors as they are, and the view's depth as is, as a
//   scalar.
// - `down_main`: each later level, the binomial mean of the 4 by 4 under it, weighed 1, 3, 3, 1 each
//   way, as reflections.slang's `blur_main` takes it. So each keeps the middle of what it averages:
//   texel `c` of level `n` is centered on pixel `(c + 0.5) * 2^n`, and a level sampled at a pixel's
//   share of the view reads what's round that pixel.
//
// `Push` matches `Push` in src/behind.rs field for field.

#include "common.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(0, 0)]] Texture2D<float> depths[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];
[[vk::binding(2, 0)]] [format("r32f")] RWTexture2DArray<float> scalars[];

struct Push {
    // What's written, in texels, and what's read.
    uint2 size;
    uint2 source_size;
    // What's read, bindless: the view's colors, or the level before.
    uint source;
    // The level written, a storage slot.
    uint target;
    // `copy_main`'s: the view's depth, bindless, and its copy, a storage slot.
    uint depth;
    uint depth_target;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

// Texels across and down a workgroup: `GROUP` in src/behind.rs.
static const uint GROUP = 8;

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void copy_main(uint3 thread: SV_DispatchThreadID) {
    uint2 at = thread.xy;
    if (any(at >= push.size)) {
        return;
    }
    float3 color = textures[push.source].Load(int3(int2(at), 0)).rgb;
    storage[push.target][uint3(at, 0)] = float4(finite(color), 1.0);
    scalars[push.depth_target][uint3(at, 0)] = depths[push.depth].Load(int3(int2(at), 0));
}

// The level before's texel at `at`: its nearest edge texel past its sides, as a clamping sampler
// reads it.
float3 finer_at(int2 at) {
    int2 kept = clamp(at, int2(0), int2(push.source_size) - 1);
    return textures[push.source].Load(int3(kept, 0)).rgb;
}

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void down_main(uint3 thread: SV_DispatchThreadID) {
    uint2 at = thread.xy;
    if (any(at >= push.size)) {
        return;
    }
    static const float WEIGHTS[4] = { 1.0, 3.0, 3.0, 1.0 };
    int2 first = int2(at) * 2 - 1;
    float3 sum = float3(0.0);
    for (int y = 0; y < 4; y++) {
        for (int x = 0; x < 4; x++) {
            sum += WEIGHTS[x] * WEIGHTS[y] * finer_at(first + int2(x, y));
        }
    }
    storage[push.target][uint3(at, 0)] = float4(sum / 64.0, 1.0);
}
