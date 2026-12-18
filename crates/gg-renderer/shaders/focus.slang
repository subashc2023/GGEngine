// Finds what the view shows in its near-median depth band, for bounce light's cascades to stand
// round (src/bounce_light.rs's `Focus` reads `band_main`'s result back).
//
// - `clear_main` empties the bins.
// - `focus_main`, a point every `STRIDE` pixels each way, a thread a point: each point the view's
//   depth shows, the sky left out, goes in the bin of its distance from the eye, `PER_OCTAVE` bins
//   an octave from 2^`NEAREST` units. A bin counts its points and sums their unit ways from the
//   eye in 1/`UNIT`s, into the workgroup's bins, which then add into the buffer's: integer sums,
//   the same in any order.
// - `band_main`, one thread, finds the focus: the mean point of the near-median band, from where
//   the nearest `NEAR_SHARE` of the points ends to `BAND_BINS` bins on, an octave. A bin's points
//   count at its middle's distance, along the mean of their ways. One thread sums in one order, so
//   the same bins give the same focus.
//
// `FocusPush` matches `FocusPush` in src/bounce_light.rs field for field (112 bytes).

[[vk::binding(0, 0)]] Texture2D<float> depths[];

// The bins, the bins an octave, the nearest bin's log2 distance, and what a way's sums count as
// one. `BINS` is `FOCUS_BINS` in src/bounce_light.rs.
static const uint BINS = 96;
static const float PER_OCTAVE = 4.0;
static const float NEAREST = -6.0;
static const float UNIT = 1024.0;

// The pixels between the points read, each way, and a workgroup's threads each way: `STRIDE` and
// `GROUP` in src/bounce_light.rs.
static const uint STRIDE = 8;
static const uint GROUP = 8;

// The share of the points nearer than the band (near-median so foreground pillars don't teleport
// cascades), and the band's width in bins.
static const float NEAR_SHARE = 0.35;
static const uint BAND_BINS = 4;

struct FocusPush {
    // From the frame's clip space to its world, homogeneous: the depth's own, jitter and all.
    float4x4 world_from_clip;
    // Where the view sees from, in the frame's world.
    float3 eye;
    // The view's depth, a bindless texture.
    uint depth;
    // The view's size in pixels.
    uint2 size;
    // `BINS` bins of four: the count of points, then the sums of their unit ways along X, Y and Z.
    int* bins;
    // The focus `band_main` finds: in XYZ, the band's mean point from the eye, in the world's
    // units; in W, how many points the band holds, 0 for none.
    float4* focus;
    uint2 unused;
};
[[vk::push_constant]] ConstantBuffer<FocusPush> push;

[shader("compute")]
[numthreads(BINS, 1, 1)]
void clear_main(uint3 thread: SV_DispatchThreadID) {
    for (uint i = 0; i < 4; i++) {
        push.bins[thread.x * 4 + i] = 0;
    }
}

groupshared int binned[BINS * 4];

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void focus_main(uint3 thread: SV_DispatchThreadID, uint index: SV_GroupIndex) {
    for (uint i = index; i < BINS * 4; i += GROUP * GROUP) {
        binned[i] = 0;
    }
    GroupMemoryBarrierWithGroupSync();
    uint2 pixel = thread.xy * STRIDE + STRIDE / 2;
    if (all(pixel < push.size)) {
        float depth = depths[push.depth].Load(int3(int2(pixel), 0));
        // Reversed depth: 0 is the farthest, the sky or the clear color.
        if (depth > 0.0) {
            float2 clip = (float2(pixel) + 0.5) / float2(push.size) * 2.0 - 1.0;
            float4 point = mul(push.world_from_clip, float4(clip, depth, 1.0));
            float3 from_eye = point.xyz / point.w - push.eye;
            float distance = length(from_eye);
            // NaN fails the test too.
            if (distance > 0.0 && distance < 1e30) {
                float octaves = log2(distance) - NEAREST;
                uint bin = uint(clamp(octaves * PER_OCTAVE, 0.0, float(BINS - 1)));
                int3 way = int3(round(from_eye / distance * UNIT));
                InterlockedAdd(binned[bin * 4], 1);
                InterlockedAdd(binned[bin * 4 + 1], way.x);
                InterlockedAdd(binned[bin * 4 + 2], way.y);
                InterlockedAdd(binned[bin * 4 + 3], way.z);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint i = index; i < BINS * 4; i += GROUP * GROUP) {
        int value = binned[i];
        if (value != 0) {
            InterlockedAdd(push.bins[i], value);
        }
    }
}

[shader("compute")]
[numthreads(1, 1, 1)]
void band_main() {
    uint total = 0;
    for (uint bin = 0; bin < BINS; bin++) {
        total += uint(push.bins[bin * 4]);
    }
    uint nearer = max(uint(ceil(float(total) * NEAR_SHARE)), 1);
    uint first = BINS;
    uint running = 0;
    for (uint bin = 0; bin < BINS && first == BINS; bin++) {
        running += uint(push.bins[bin * 4]);
        if (running >= nearer) {
            first = bin;
        }
    }
    float3 sum = float3(0.0);
    float points = 0.0;
    for (uint bin = first; bin < min(first + BAND_BINS, BINS); bin++) {
        float distance = exp2(NEAREST + (float(bin) + 0.5) / PER_OCTAVE);
        int3 ways = int3(push.bins[bin * 4 + 1], push.bins[bin * 4 + 2], push.bins[bin * 4 + 3]);
        sum += float3(ways) / UNIT * distance;
        points += float(push.bins[bin * 4]);
    }
    // Stored whatever it found: AMD's driver drops a pushed pointer stored behind a branch
    // (exposure.slang's `average_main`).
    *push.focus = points > 0.0 ? float4(sum / points, points) : float4(0.0);
}
