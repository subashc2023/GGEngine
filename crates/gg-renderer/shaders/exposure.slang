// The view's light metered for its exposure to adapt to, as Unreal's histogram meters it: a
// histogram of each pixel's log2 luminance, in candela per square meter, and that log2's mean over
// the pixels between two percentiles. Bins rank pixels and accumulate their fractional offsets
// within each bin so every bin's mean log2 luminance is continuous across bin edges; a bin a
// percentile cuts counts for its share inside.
//
// Three passes:
// - `clear_main` empties the histogram counts and fractional sums.
// - `histogram_main`, a pixel a thread, undoes the frame's exposure to get each pixel's luminance
//   and counts it into the workgroup's bins and fractional sums, which then add into the
//   histogram's: atomic adds per bin per workgroup, not per pixel.
// - `average_main`, a bin a thread, one workgroup, ranks the pixels by bin, darkest first, and
//   writes the mean and how many pixels it counted.
//
// `Push` matches `ExposurePush` in src/exposure.rs field for field.

#include "common.slang"
#include "color_grading.slang"

[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(1, 0)]] SamplerState samplers[];

// The histogram's bins, and bins a stop, from 2^LOWEST candela per square meter, darker than
// starlight, to 2^20, which only the sun's disk and lamps' filaments pass: `BINS`, `PER_STOP` and
// `LOWEST` in src/exposure.rs.
static const uint BINS = 256;
static const float PER_STOP = 8.0;
static const float LOWEST = -12.0;

// Fixed-point scale for each pixel's fractional position within its bin: 2^20 (1,048,576) fits
// GROUP * GROUP = 256 threads in a 32-bit workgroup sum without overflow and resolves
// 1 / (8 * 2^20) = 1.19e-7 stops.
static const uint FRAC_SCALE = 1u << 20u;

// A histogram workgroup's pixels across and down, a bin a thread: `GROUP` in src/exposure.rs.
static const uint GROUP = 16;

struct Push {
    // Three BINS-word arrays: each bin's pixel count (`bins[0..BINS]`), then its 64-bit
    // fixed-point fractional sum (`bins[BINS..2*BINS]` low 32 bits, `bins[2*BINS..3*BINS]` high
    // 32 bits).
    uint* bins;
    // What the meter found: the counted pixels' mean log2 luminance, and how many it counted, as
    // two 32-bit float bit patterns.
    uint* metered;
    // The view's size in pixels, and its colors, a bindless texture.
    uint2 size;
    uint colors;
    // 1 over what lit shading multiplied light by this frame: what takes the view's colors back to
    // luminance.
    float unexposed;
    // The percentiles the meter counts between, as fractions.
    float low;
    float high;
    // The view's lit-pixel mask, a bindless texture (0 meters all pixels).
    uint lit;
    uint unused;
};
[[vk::push_constant]] ConstantBuffer<Push> push;

[shader("compute")]
[numthreads(BINS, 1, 1)]
void clear_main(uint3 thread: SV_DispatchThreadID) {
    push.bins[thread.x] = 0;
    push.bins[BINS + thread.x] = 0;
    push.bins[2u * BINS + thread.x] = 0;
}

groupshared uint counted[BINS];
groupshared uint wg_frac[BINS];

[shader("compute")]
[numthreads(GROUP, GROUP, 1)]
void histogram_main(uint3 thread: SV_DispatchThreadID, uint index: SV_GroupIndex) {
    counted[index] = 0;
    wg_frac[index] = 0;
    GroupMemoryBarrierWithGroupSync();
    if (all(thread.xy < push.size)) {
        bool is_lit = push.lit == 0
            || textures[push.lit].SampleLevel(
                   samplers[LINEAR_CLAMP],
                   (float2(thread.xy) + 0.5) / float2(push.size),
                   0.0).r >= 0.5;
        if (is_lit) {
            float3 color = finite(textures[push.colors].Load(int3(int2(thread.xy), 0)).rgb);
            float stops = log2(dot(color, LUMA) * push.unexposed) - LOWEST;
            // Darker than the lowest bin, black included, as a sky after dusk, isn't metered, so
            // a view half such sky meters what's lit. NaN fails the test too.
            if (stops >= 0.0) {
                float pos = min(stops * PER_STOP, float(BINS));
                uint bin = min(uint(pos), BINS - 1u);
                float fraction = saturate(pos - float(bin));
                uint q = uint(round(fraction * float(FRAC_SCALE)));
                InterlockedAdd(counted[bin], 1);
                InterlockedAdd(wg_frac[bin], q);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint count = counted[index];
    if (count > 0) {
        InterlockedAdd(push.bins[index], count);
        uint sum = wg_frac[index];
        if (sum > 0) {
            uint prev;
            InterlockedAdd(push.bins[BINS + index], sum, prev);
            if (prev + sum < prev) {
                InterlockedAdd(push.bins[2u * BINS + index], 1u);
            }
        }
    }
}

groupshared uint ranks[BINS];
groupshared float2 sums[BINS];

[shader("compute")]
[numthreads(BINS, 1, 1)]
void average_main(uint3 thread: SV_DispatchThreadID) {
    uint bin = thread.x;
    uint count = push.bins[bin];
    uint lo = push.bins[BINS + bin];
    uint hi = push.bins[2u * BINS + bin];
    // An inclusive scan of the counts: the rank past each bin's last pixel.
    ranks[bin] = count;
    GroupMemoryBarrierWithGroupSync();
    if (bin == 0) {
        uint running = 0;
        for (uint i = 0; i < BINS; ++i) {
            running += ranks[i];
            ranks[i] = running;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    // Ranks counted, from the darkest pixel's 0: those between the percentiles, but at least the
    // pixel at the low one, so percentiles of one value meter it.
    float total = float(ranks[BINS - 1]);
    float low = min(push.low * total, total - 1.0);
    float high = max(push.high * total, low + 1.0);
    float end = float(ranks[bin]);
    float start = end - float(count);
    float weight = max(min(end, high) - max(start, low), 0.0);
    float frac_mean = select(
        count > 0,
        (float(hi) * 4294967296.0 + float(lo)) / (float(max(count, 1u)) * float(FRAC_SCALE)),
        0.5);
    float mean_stop = LOWEST + (float(bin) + frac_mean) / PER_STOP;
    sums[bin] = float2(weight * mean_stop, weight);
    GroupMemoryBarrierWithGroupSync();
    for (uint apart = BINS / 2; apart > 0; apart >>= 1) {
        if (bin < apart) {
            sums[bin] += sums[bin + apart];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    // Every thread exchanges one of the two words without branching: AMD's driver (25.10.30.02)
    // drops a pushed pointer stored behind `if (bin == 0)` under slangc 2026.20, writing to
    // address 0. Every thread targeting a word writes the same bits.
    float2 sum = sums[0];
    float mean = select(sum.y > 0.0, sum.x / max(sum.y, 1e-20), 0.0);
    uint slot = bin & 1;
    uint old;
    InterlockedExchange(push.metered[slot], asuint(select(slot == 0, mean, sum.y)), old);
}
