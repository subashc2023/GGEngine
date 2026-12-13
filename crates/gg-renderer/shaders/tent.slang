// The tent by which bloom.slang's upsamples and its last pass read the level below, and by which
// tonemap.slang reads the bloom's first level where it blends the bloom in.
//
// The shader that includes it has `float3 sampled(float2 at)`: the level below's bilinear tap at
// `at`, in its texels from its top left.

// The level below at the middle of the upper level's `texel`: a 3 by 3 tent of bilinear taps a
// texel of the level below apart, taken as 2 by 2 taps.
//
// The texel's middle is a quarter of a texel of the level below from that level's nearest texel's
// middle. So each way the tent's three taps weigh four texels 1, 5, 7 and 3 sixteenths, the 7 the
// nearest's and the 3 the one past it. A bilinear tap 0.55 of a texel from the middle toward the
// nearest weighs those two as 7 to 3, and one eleven twelfths of a texel the other way the 5 and
// the 1 as 5 to 1. An even texel's nearest is after its middle, and an odd one's before.
//
// A GPU rounds a bilinear tap's weights to its subtexel precision, 1/256 on most. Each texel's
// weight then moves by up to a twentieth of a percent of the whole, and at Vulkan's least, 1/16,
// by under one percent. The nine taps' quarters are exact at either.
float3 tent(uint2 texel) {
    float2 at = (float2(texel) + 0.5) * 0.5;
    bool2 odd = (texel & 1) != 0;
    float2 before = at - select(odd, float2(0.55), float2(11.0 / 12.0));
    float2 after = at + select(odd, float2(11.0 / 12.0), float2(0.55));
    // The taps before weigh this much each way, and those after the rest.
    float2 w = select(odd, float2(0.625), float2(0.375));
    return w.x * w.y * sampled(before)
        + (1.0 - w.x) * w.y * sampled(float2(after.x, before.y))
        + w.x * (1.0 - w.y) * sampled(float2(before.x, after.y))
        + (1.0 - w.x) * (1.0 - w.y) * sampled(after);
}
