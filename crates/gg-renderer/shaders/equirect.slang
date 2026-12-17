// What the sky's shaders and trace.slang share:
// - where a world way falls in an equirectangular image, mapped as Khronos's glTF Sample Renderer
//   and three.js do: center column toward +X, a quarter across toward -Z, top row straight up;
// - a cube face's texel as its way, by Vulkan's table of cube map faces, and back.

#include "common.slang"

// `Sampler::LinearRepeat`'s index in the bindless set.
static const uint LINEAR_REPEAT = 2;

// The arcsine of `a`, from -0.5 to 0.5, by Cephes' `asinf` polynomial: within 3e-7 of it.
float small_asin(float a) {
    float z = a * a;
    float p = (((4.2163199048e-2 * z + 2.4181311049e-2) * z + 4.5470025998e-2) * z
               + 7.4953002686e-2) * z + 1.6666752422e-1;
    return p * z * a + a;
}

// The arccosine of `x`, from -1 to 1, as Cephes' `acosf` works it out: within 1e-6 of it.
//
// A GPU's own may stray by 4096 ULP of its result, as Vulkan lets it. KosmicKrisp's strays 7e-5
// either way of 0, so an image sky's horizon read through it steps by twice that: a fortieth of a
// texel of a 1K sky, 2% of a sharp horizon's light in the pixels along it.
float exact_acos(float x) {
    if (x < -0.5) {
        return PI - 2.0 * small_asin(sqrt(0.5 * (1.0 + x)));
    }
    if (x > 0.5) {
        return 2.0 * small_asin(sqrt(0.5 * (1.0 - x)));
    }
    return 0.5 * PI - small_asin(x);
}

// The arctangent of `t`, from 0 to 1, by Cephes' `atanf`: within 2e-7 of it. Its polynomial holds
// up to tan(π/8). Past that, it's π/4 more than the arctangent of (t - 1) / (t + 1).
float small_atan(float t) {
    float turned = 0.0;
    if (t > 0.41421356) {
        turned = 0.25 * PI;
        t = (t - 1.0) / (t + 1.0);
    }
    float z = t * t;
    float p = ((8.05374449538e-2 * z - 1.38776856032e-1) * z + 1.99777106478e-1) * z
        - 3.33329491539e-1;
    return turned + (p * z * t + t);
}

// The angle of point (`x`, `y`) about the origin from +X toward +Y, from -π to π, as Cephes'
// `atan2f` works it out: within 1e-6 of it, where a GPU's own may stray as `exact_acos` says. The
// smaller of the two over the larger takes `small_atan`, the rest the quadrant's right angles.
float exact_atan2(float y, float x) {
    float ax = abs(x);
    float ay = abs(y);
    if (!(max(ax, ay) > 0.0)) {
        return 0.0;
    }
    float angle = ay > ax ? 0.5 * PI - small_atan(ax / ay) : small_atan(ay / ax);
    angle = x < 0.0 ? PI - angle : angle;
    return y < 0.0 ? -angle : angle;
}

// The color `image`, `size` texels, holds the way `direction`, a unit vector, from its first
// level. Filtered across its left and right edges, which meet, not its top and bottom, which don't.
float3 equirect(Texture2D image, SamplerState repeat, float2 size, float3 direction) {
    float u = 0.5 + exact_atan2(direction.z, direction.x) / (2.0 * PI);
    float v = exact_acos(clamp(direction.y, -1.0, 1.0)) / PI;
    float edge = 0.5 / size.y;
    return image.SampleLevel(repeat, float2(u, clamp(v, edge, 1.0 - edge)), 0.0).rgb;
}

// The way point `texel` of cube face `face`, `size` texels a side, stands for, as Vulkan picks a
// face and point by a way. `texel` is from the face's top left, centers half a texel in. Faces: +X,
// -X, +Y, -Y, +Z, -Z.
float3 cube_direction(uint face, float2 texel, float size) {
    float2 st = texel / size * 2.0 - 1.0;
    float3 direction;
    switch (face) {
    case 0: direction = float3(1.0, -st.y, -st.x); break;
    case 1: direction = float3(-1.0, -st.y, st.x); break;
    case 2: direction = float3(st.x, 1.0, st.y); break;
    case 3: direction = float3(st.x, -1.0, -st.y); break;
    case 4: direction = float3(st.x, -st.y, 1.0); break;
    default: direction = float3(-st.x, -st.y, -1.0); break;
    }
    return normalize(direction);
}

// The face way `d` falls on, by its largest axis, and its point there from -1 to 1, as
// `cube_direction`'s `texel / size * 2 - 1`.
float2 cube_point(float3 d, out uint face) {
    float3 a = abs(d);
    if (a.x >= a.y && a.x >= a.z) {
        face = d.x > 0.0 ? 0 : 1;
        return float2(d.x > 0.0 ? -d.z : d.z, -d.y) / a.x;
    }
    if (a.y >= a.z) {
        face = d.y > 0.0 ? 2 : 3;
        return float2(d.x, d.y > 0.0 ? d.z : -d.z) / a.y;
    }
    face = d.z > 0.0 ? 4 : 5;
    return float2(d.z > 0.0 ? d.x : -d.x, -d.y) / a.z;
}
