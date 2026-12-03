// Sprites: the engine's quad showing a rectangle of a texture, tinted, drawn by its alpha. Corners
// are positions in its own space and where they fall in the rectangle. An instance per sprite,
// with its own transform, ID and parameters; fully transparent fragments write no ID, so picks
// find what's behind. `Sprite` matches `Params` in src/sprite.rs byte for byte, `rect` as
// `top_left` then `bottom_right`.
//
// Only the texels the rectangle covers are sampled, so a sheet's cells packed edge to edge don't
// bleed: Godot's region filter clip, which Godot makes optional and insets by half a texel. Fogged
// at its corners, as fog.slang says.
//
// A lit sprite shades by shading.slang's `lit`, as a blending model's surface: its color, facing
// along its transform's +Z, bent by its normal map, with its surface map's occlusion, roughness and
// metalness. Its maps load as sRGB colors, as every sprite texture does, so their samples are
// encoded back to the bytes the files hold.

#include "shading.slang"
#include "fog.slang"

struct Sprite {
    // Linear RGBA, alpha not multiplied in.
    float4 color;
    // In texture coordinates.
    float2 top_left;
    float2 bottom_right;
    uint texture;
    uint sampler;
    uint normal_map;
    uint surface_map;
    // `LIT`, `NORMAL_MAP` and `SURFACE_MAP`.
    uint flags;
};

// `Params::flags` in src/sprite.rs.
static const uint LIT = 1;
static const uint NORMAL_MAP = 2;
static const uint SURFACE_MAP = 4;

[[vk::push_constant]] ConstantBuffer<Push<Corner, Sprite>> push;

struct Varyings {
    float4 position : SV_Position;
    // The fog at its corners, from fog.slang's `fog_at`.
    float4 fog;
    float2 uv;
    // Where the fragment stage may sample, in texture coordinates: least corner, then greatest.
    nointerpolation float4 inside;
    nointerpolation uint instance;
    nointerpolation uint2 id;
    // For a lit sprite: where the fragment is, which way the sprite faces, and its +X with the
    // sign that mirrors its +Y, as a glTF tangent's W.
    float3 world;
    nointerpolation float3 normal;
    nointerpolation float4 tangent;
};

// `value`, each channel 0 to 1 and linear, as the sRGB-encoded byte over 255 that decoded to it.
float3 encoded(float3 value) {
    float3 v = saturate(value);
    return select(v <= 0.0031308, v * 12.92, 1.055 * pow(v, 1.0 / 2.4) - 0.055);
}

// How far a texture coordinate times its texture's size can round off, in texels: about a
// thousandth at 8,192. An edge that near a texel's is taken as on it, and the bounds keep that far
// inside texel centers, which a sampler truncating within a texel could cross.
static const float ROUNDING = 1.0 / 256.0;

[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    Corner corner = push.vertices[index];
    Sprite sprite = push.params[instance];
    float4 world = mul(push.transforms[instance], float4(corner.position, 1.0));
    Varyings out;
    out.position = mul(push.clip_from_world, world);
    Frame frame = *push.frame;
    out.fog = fog_at(frame, world.xyz);
    out.uv = lerp(sprite.top_left, sprite.bottom_right, corner.uv);
    // The centers of the outermost texels the rectangle touches: between them neither a linear
    // sampler (2 by 2 texels) nor a nearest one reaches past its edges. A rectangle within a texel
    // samples its center. The max keeps the bounds ordered, as clamp needs, for one of no width on
    // a texel's edge; the nudge stops halfway.
    uint width, height;
    textures[NonUniformResourceIndex(sprite.texture)].GetDimensions(width, height);
    float2 size = float2(width, height);
    float2 least = floor(min(sprite.top_left, sprite.bottom_right) * size + ROUNDING) + 0.5;
    float2 most = ceil(max(sprite.top_left, sprite.bottom_right) * size - ROUNDING) - 0.5;
    float2 nudge = clamp((most - least) / 2.0, 0.0, ROUNDING);
    out.inside = float4(least + nudge, max(least, most) - nudge) / float4(size, size);
    out.instance = instance;
    out.id = push.ids[instance];
    out.world = world.xyz;
    float3x3 turn = (float3x3)push.transforms[instance];
    float3 across = mul(turn, float3(1.0, 0.0, 0.0));
    float3 up = mul(turn, float3(0.0, 1.0, 0.0));
    float3 out_of = mul(turn, float3(0.0, 0.0, 1.0));
    // A mirroring transform's +Z is still the face's normal, and its bitangent is its +Y.
    float mirrored = dot(cross(across, up), out_of) < 0.0 ? -1.0 : 1.0;
    out.normal = normalize(cross(across, up)) * mirrored;
    out.tangent = float4(across, mirrored);
    return out;
}

[shader("fragment")]
MarkedTargets fragment_main(Varyings input) {
    Sprite sprite = push.params[input.instance];
    // A draw's sprites sample their own textures, so the index can differ across it. Sampling
    // decodes sRGB to linear.
    Texture2D texture = textures[NonUniformResourceIndex(sprite.texture)];
    SamplerState sampler = samplers[NonUniformResourceIndex(sprite.sampler)];
    float2 uv = clamp(input.uv, input.inside.xy, input.inside.zw);
    // Before any branch, for a lit sprite's maps to sample at the texture's level.
    float2 across = ddx(uv);
    float2 down = ddy(uv);
    float4 color = texture.Sample(sampler, uv) * sprite.color;
    // Its ID would hide what's behind from picks. With no depth written, discarding keeps early
    // depth tests.
    if (color.a == 0.0) {
        discard;
    }
    if ((sprite.flags & LIT) == 0) {
        // Marked by its alpha, so TAA follows what it shows as it moves or animates.
        return marked(unlit_in_mode(push.frame.view_mode, fogged(input.fog, color)), input.id);
    }
    Material material;
    material.base_color = float4(1.0);
    material.emissive = float3(0.0);
    // Times the surface's blue and green, as a glTF material's factors.
    material.metallic = 1.0;
    material.roughness = 1.0;
    material.normal_scale = 1.0;
    material.occlusion_strength = 1.0;
    material.cutoff = 0.0;
    material.flags = 0;
    material.specular = float3(0.0);
    material.glossiness = 0.0;
    float2 mapped = float2(0.0);
    if ((sprite.flags & NORMAL_MAP) != 0) {
        Texture2D normals = textures[NonUniformResourceIndex(sprite.normal_map)];
        mapped = encoded(normals.SampleGrad(sampler, uv, across, down).rgb).xy * 2.0 - 1.0;
        material.flags = NORMAL_MAPPED;
    }
    // Rough, not metallic and unoccluded without a map.
    float4 surface = float4(1.0, 1.0, 0.0, 1.0);
    if ((sprite.flags & SURFACE_MAP) != 0) {
        Texture2D surfaces = textures[NonUniformResourceIndex(sprite.surface_map)];
        surface.rgb = encoded(surfaces.SampleGrad(sampler, uv, across, down).rgb);
    }
    // Loaded whole for its lights' address, as model.slang's fragments load it.
    Frame whole = loadAligned<8>(push.frame);
    float4 shaded = lit(push.frame, whole.lights, material, input.world, input.normal,
                        input.tangent, true, color, surface, roughness_of(material, surface),
                        mapped, surface.r, float3(0.0), float4(0.0));
    return marked(fogged(input.fog, shaded), input.id);
}
