// The whole view out of focus, as behind a menu: the first and last passes round bloom.slang's
// chain, whose downsamples and upsamples run between them.
//
// - Bloom keeps some of every level, so it glows round a sharp view. A blur keeps only its deepest:
//   each upsample above replaces its level.
// - The deepest is laid over the one above by a share, so the blur widens smoothly from none rather
//   than by a level at a time.
// - Colors go through the chain weighed down by their brightest channel, `weighed`, and come back
//   by `unweighed`. So the blur is about as the view shows: a sun or a lamp, hundreds of times
//   white, becomes a soft spot, and doesn't wash the view out. Even colors come back as they were.
//
// `Push` matches `BlurPush` in src/view_blur.rs field for field.

#include "common.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];
[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

// A workgroup's texels across and down: `GROUP` in src/bloom.rs.
static const uint GROUP = 8;

struct Push {
    // The size written: the first level's, then the view's.
    uint2 size;
    // The first level's size, for the last pass, and the view's, for the first.
    uint2 source_size;
    // The view's colors, and the first level for the last pass, in the bindless set.
    uint view;
    uint level;
    // What's written, a bindless storage image.
    uint target;
    // How far the last pass goes from the view toward the first level: 1 past the first level's
    // own reach.
    float share;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

float most(float3 color) {
    return max(color.r, max(color.g, color.b));
}

// `color` over 1 plus its brightest channel: from 0 to 1.
float3 weighed(float3 color) {
    return color / (1.0 + most(color));
}

// The color `weighed` took here. A half float's step below 1 is 1/2048, so light comes back up to
// about 2,000 times white, where every tonemapper shows its brightest.
float3 unweighed(float3 color) {
    return color / max(1.0 - most(color), 1.0 / 2048.0);
}

// The view's color at `at`, clamped to its edges, weighed.
float3 drawn(int2 at) {
    at = clamp(at, int2(0, 0), int2(push.source_size) - 1);
    return weighed(finite(textures[push.view].Load(int3(at, 0)).rgb));
}

// The first level, half the view each way, rounded up: 4 by 4 pixels, 1 3 3 1 each way. They're
// read one by one because the view's colors can be infinite or NaN. Weighed colors have no
// fireflies, and every level below smooths them again, so bloom.slang's 6 by 6 would show no
// better.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void first_main(uint3 thread: SV_DispatchThreadID) {
    if (any(thread.xy >= push.size)) {
        return;
    }
    int2 at = int2(thread.xy) * 2 - 1;
    float3 sum = 0.0;
    [ForceUnroll]
    for (int y = 0; y < 4; y++) {
        [ForceUnroll]
        for (int x = 0; x < 4; x++) {
            float weight = (x == 0 || x == 3 ? 1.0 : 3.0) * (y == 0 || y == 3 ? 1.0 : 3.0);
            sum += drawn(at + int2(x, y)) * weight;
        }
    }
    storage[push.target][uint3(thread.xy, 0)] = float4(sum / 64.0, 1.0);
}

// The first level's bilinear tap at `at`, in its texels from its top left.
float3 sampled(float2 at) {
    float2 uv = at / float2(push.source_size);
    return textures[push.level].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0).rgb;
}

// The view blurred, its alpha kept: lerped toward the first level, as the mean of four taps half a
// texel off. The levels below have smoothed it, so bloom.slang's nine would show no better.
[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void last_main(uint3 thread: SV_DispatchThreadID) {
    if (any(thread.xy >= push.size)) {
        return;
    }
    float2 at = (float2(thread.xy) + 0.5) * 0.5;
    float3 sum = sampled(at + float2(-0.5, -0.5)) + sampled(at + float2(0.5, -0.5))
        + sampled(at + float2(-0.5, 0.5)) + sampled(at + float2(0.5, 0.5));
    float4 view = textures[push.view].Load(int3(thread.xy, 0));
    float3 color = lerp(weighed(finite(view.rgb)), sum / 4.0, push.share);
    storage[push.target][uint3(thread.xy, 0)] = float4(unweighed(color), view.a);
}
