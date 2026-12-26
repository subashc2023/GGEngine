// Sprites: the engine's quad showing a rectangle of a texture, tinted, drawn by its alpha. Corners
// are positions in its own space and where they fall in the rectangle. An instance per sprite,
// with its own transform, ID and parameters; fully transparent fragments write no ID, so picks
// find what's behind. `Sprite` matches `Params` in src/sprite.rs byte for byte, `rect` as
// `top_left` then `bottom_right`.
//
// Only the texels the rectangle covers are sampled, so a sheet's cells packed edge to edge don't
// bleed: Godot's region filter clip, which Godot makes optional and insets by half a texel. Nearest
// samplers filter pixel art with band-limited sharp bilinear (texel interiors flat, edges ramped
// across one screen pixel with premultiplied silhouette protection), transitioning to standard
// linear/mip filtering on minification so magnified sprites glide cleanly without aliasing or TAA
// flicker. Fogged at its corners, as fog.slang says.
//
// A lit sprite shades by shading.slang's `lit`, as a blending model's surface: its color, facing
// along its transform's +Z, bent by its normal map, with its surface map's occlusion, roughness and
// metalness. Its normal and surface maps load as UNORM values (`Texels::Map`), read as stored. For
// linear-filtered sprites, normal-map samples average over the pixel's 4 corners and fold their
// normal spread into roughness (Toksvig / vMF) so sub-texel bevels stay steady as the view moves.
//
// A sprite of `CORNER_LIGHT`, which has no maps, holds its corners' light in their places and in
// `sampler`'s spare bits, as src/sprite.rs's `params_in` packs it: 7 bits of each channel's square
// root, alike for all three, so gray light stays gray. Its color is times that light, blended
// bilinearly across the quad, so tiles lit at their corners meet without edges.
//
// A sprite with a cutoff (`CUT_OUT`, its cutoff in its flags' high 16 bits) discards where its
// alpha is below the cutoff and draws the rest at alpha 1. Drawn by this shader, it still blends
// and writes no depth. sprite_cut.slang includes this file with CUT defined, for the cut sprite
// shader: opaque, writing depth and its motion, shadowed by `shadow_main`, and fogged by the fog's
// pass as what's opaque is. Lit, it takes the view's ambient occlusion; no sprite takes
// reflections, because no pass draws a sprite's normals.
//
// A cut sprite moves from where its frame before drew it, `before`, so TAA follows it and settles
// its pixels as a model's. It marks as what blends does (mesh.slang's `MarkedTargets`) only the
// pixels whose texel differs from the one `before_texture` and `before_rect` show there: a
// flipbook's new cell takes each frame fast and leaves no trail. Marking every pixel would have
// TAA take half of each frame's offset there, and pixel art's crisp texels shimmer. A sprite of
// `UNTRACKED` has no frame before: it moves only with the view, and marks every pixel.
//
// A sprite of `SNAP` moves its origin to whole texels of its texture along its own X and Y, at its
// size: the texture's texels its rectangle spans across its transform's axes. So pixel art moving
// through the world steps a texel at a time, and its texels line up with a still one's of the same
// scale. Its shadows snap alike.

#include "common.slang"
#include "shading.slang"
#include "fog.slang"

struct Sprite {
    // Linear RGBA, alpha not multiplied in.
    float4 color;
    // In texture coordinates.
    float2 top_left;
    float2 bottom_right;
    uint texture;
    // `sampler_of` reads it: past its low 12 bits is a sprite of `CORNER_LIGHT`'s light.
    uint sampler;
    uint normal_map;
    uint surface_map;
    // The low byte holds the flags below. The high 16 bits hold a cut sprite's cutoff, 0 to 1 as
    // 0 to 65,535. For TILE the high 24 bits locate its neighbors instead.
    uint flags;
#if defined(CUT)
    // `CutParams` in src/sprite.rs adds what the frame before drew: a texture and rectangle it
    // showed lately, and the transform it drew by. Each uint apart, so `before` starts at byte 64
    // in any layout.
    uint before_texture;
    uint unused0;
    uint unused1;
    float4x4 before;
    float2 before_top_left;
    float2 before_bottom_right;
#endif
};

// `Params::flags` in src/sprite.rs.
static const uint LIT = 1;
static const uint NORMAL_MAP = 2;
static const uint SURFACE_MAP = 4;
static const uint CORNER_LIGHT = 8;
static const uint CUT_OUT = 16;
static const uint SNAP = 32;
static const uint UNTRACKED = 64;
static const uint TILE = 128;

// The alpha below which `sprite` is cut out.
float cutoff_of(Sprite sprite) {
    return float(sprite.flags >> 16) / 65535.0;
}

// The index of `sprite`'s sampler.
uint sampler_of(Sprite sprite) {
    return sprite.sampler & 0xfff;
}

#if defined(KEPT)
// A sprite the renderer keeps between frames: `KeptSprite` in src/kept_sprites.rs, field for field.
// Only vectors of four and single words, so it's laid out alike under any layout.
struct KeptSprite {
    // Where the tick before left it: its translation from the frame's origin, then its scale's X.
    float4 from;
    // A quaternion, XYZW.
    float4 from_rotation;
    // Where the latest tick left it, likewise.
    float4 to;
    float4 to_rotation;
    // `from`'s scale's Y and Z, then `to`'s.
    float4 scales;
    // `Sprite`'s fields, in order.
    float4 color;
    float4 rect;
    uint texture;
    uint sampler;
    uint normal_map;
    uint surface_map;
    uint flags;
    // Its ID's low and high halves.
    uint id_low;
    uint id_high;
    uint unused;
};

// `Push` for kept sprites, offset for offset: the renderer's table where the transforms are, and
// each instance's slot in it where the parameters are.
struct KeptPush {
    float4x4 clip_from_world;
    Corner* vertices;
    KeptSprite* sprites;
    uint2* ids;
    uint* slots;
    float2 view;
    Frame* frame;
    uint2* meshlets;
    uint draw;
    uint previous;
};

[[vk::push_constant]] ConstantBuffer<KeptPush> push;

KeptSprite kept_at(uint instance) {
    return push.sprites[push.slots[instance]];
}

Sprite sprite_at(uint instance) {
    KeptSprite kept = kept_at(instance);
    Sprite sprite;
    sprite.color = kept.color;
    sprite.top_left = kept.rect.xy;
    sprite.bottom_right = kept.rect.zw;
    sprite.texture = kept.texture;
    sprite.sampler = kept.sampler;
    sprite.normal_map = kept.normal_map;
    sprite.surface_map = kept.surface_map;
    sprite.flags = kept.flags;
    return sprite;
}

// Each component equal in both as `to` has it, else `alpha` of the way, as gg-world's `between`
// blends on the CPU.
float3 blended(float3 from, float3 to, float alpha) {
    return select(from == to, to, lerp(from, to, alpha));
}

// `alpha` of the way from `from` to `to` the shorter way round, normalized, as glam's `Quat::lerp`.
float4 turned(float4 from, float4 to, float alpha) {
    if (all(from == to)) {
        return to;
    }
    float bias = dot(from, to) >= 0.0 ? 1.0 : -1.0;
    return normalize(from + (to * bias - from) * alpha);
}

// The transform `alpha` of the way, as glam's `Mat4::from_scale_rotation_translation`.
float4x4 transform_at(uint instance) {
    KeptSprite kept = kept_at(instance);
    float alpha = push.frame.alpha;
    float3 t = blended(kept.from.xyz, kept.to.xyz, alpha);
    float3 s = blended(float3(kept.from.w, kept.scales.xy), float3(kept.to.w, kept.scales.zw),
                       alpha);
    float4 q = turned(kept.from_rotation, kept.to_rotation, alpha);
    float3 q2 = q.xyz * 2.0;
    float xx = q.x * q2.x, yy = q.y * q2.y, zz = q.z * q2.z;
    float xy = q.x * q2.y, xz = q.x * q2.z, yz = q.y * q2.z;
    float wx = q.w * q2.x, wy = q.w * q2.y, wz = q.w * q2.z;
    float3 x = float3(1.0 - (yy + zz), xy + wz, xz - wy) * s.x;
    float3 y = float3(xy - wz, 1.0 - (xx + zz), yz + wx) * s.y;
    float3 z = float3(xz + wy, yz - wx, 1.0 - (xx + yy)) * s.z;
    // Rows: each holds the axes' and the translation's share of one coordinate.
    return float4x4(float4(x.x, y.x, z.x, t.x), float4(x.y, y.y, z.y, t.y),
                    float4(x.z, y.z, z.z, t.z), float4(0.0, 0.0, 0.0, 1.0));
}

uint2 id_at(uint instance) {
    KeptSprite kept = kept_at(instance);
    return uint2(kept.id_low, kept.id_high);
}
#else
[[vk::push_constant]] ConstantBuffer<Push<Corner, Sprite>> push;

Sprite sprite_at(uint instance) {
    return push.params[instance];
}

float4x4 transform_at(uint instance) {
    return push.transforms[instance];
}

uint2 id_at(uint instance) {
    return push.ids[instance];
}
#endif

struct Varyings {
    float4 position : SV_Position;
    // The fog at its corners, from fog.slang's `fog_at`.
    float4 fog;
    float2 uv;
    // Where on the quad: (0, 0) top left to (1, 1) bottom right, for its corners' light.
    float2 quad;
    // Where the fragment stage may sample, in texture coordinates: least corner, then greatest.
    nointerpolation float4 inside;
    nointerpolation float2 tex_size;
    nointerpolation uint instance;
    nointerpolation uint2 id;
    // For a lit sprite: where the fragment is, which way the sprite faces, and its +X with the
    // sign that mirrors its +Y, as a glTF tangent's W. The +X is unit, as `shading_normal` takes a
    // tangent: as long as the sprite is wide, it would bend the normal map's X and Y that much
    // further.
    float3 world;
    nointerpolation float3 normal;
    nointerpolation float4 tangent;
#if defined(CUT)
    // How far it moved in the world since the frame before.
    float3 moved;
    // Where `before_rect` is at this point of the quad, and where its texture may be sampled, as
    // `uv` and `inside` are.
    float2 before_uv;
    nointerpolation float4 before_inside;
    nointerpolation float2 before_tex_size;
#endif
};

// The light at `sprite`'s corner `i`, from bottom left counterclockwise, as `params_in` packs it:
// the low 16 bits of its 21 in half of a map's place, the rest in `sampler`.
float3 corner_light(Sprite sprite, uint i) {
    uint low = (i < 2 ? sprite.normal_map : sprite.surface_map) >> (16 * (i & 1));
    uint packed = (low & 0xffff) | ((sprite.sampler >> (12 + 5 * i)) & 31) << 16;
    float3 root = float3(packed >> 14, (packed >> 7) & 127, packed & 127) / 127.0;
    return root * root;
}

// `sprite`'s light at `quad`, blended between its corners'.
float3 cornered(Sprite sprite, float2 quad) {
    float3 bottom = lerp(corner_light(sprite, 0), corner_light(sprite, 1), quad.x);
    float3 top = lerp(corner_light(sprite, 3), corner_light(sprite, 2), quad.x);
    return lerp(top, bottom, quad.y);
}

// How far a texture coordinate times its texture's size can round off, in texels: about a
// thousandth at 8,192. An edge that near a texel's is taken as on it, and the bounds keep that far
// inside texel centers, which a sampler truncating within a texel could cross.
static const float ROUNDING = 1.0 / 256.0;

// How far `transform`'s origin moves to whole texels of the rectangle from `top_left` to
// `bottom_right` along its X and Y, its texture `size` texels: a texel is the axis's length over
// the texels the rectangle spans along it. None along an axis of no length or no texels.
float3 snapped(float4x4 transform, float2 top_left, float2 bottom_right, float2 size) {
    float3 origin = mul(transform, float4(0.0, 0.0, 0.0, 1.0)).xyz;
    float2 texels = abs(bottom_right - top_left) * size;
    float3 axes[2] = { mul((float3x3)transform, float3(1.0, 0.0, 0.0)),
                       mul((float3x3)transform, float3(0.0, 1.0, 0.0)) };
    float3 shift = float3(0.0);
    [ForceUnroll]
    for (uint i = 0; i < 2; i++) {
        float span = length(axes[i]);
        if (span > 0.0 && texels[i] > 0.0) {
            float3 unit = axes[i] / span;
            float texel = span / texels[i];
            float along = dot(origin, unit);
            shift += (round(along / texel) * texel - along) * unit;
        }
    }
    return shift;
}

// Where a rectangle from `top_left` to `bottom_right` of a texture `size` texels may be sampled, in
// texture coordinates: least corner, then greatest. They're the centers of the outermost texels the
// rectangle touches: between them neither a linear sampler (2 by 2 texels) nor a nearest one
// reaches past its edges. A rectangle within a texel samples its center. The max keeps the bounds
// ordered, as clamp needs, for one of no width on a texel's edge; the nudge stops halfway.
float4 inside_of(float2 top_left, float2 bottom_right, float2 size) {
    float2 least = floor(min(top_left, bottom_right) * size + ROUNDING) + 0.5;
    float2 most = ceil(max(top_left, bottom_right) * size - ROUNDING) - 0.5;
    float2 nudge = clamp((most - least) / 2.0, 0.0, ROUNDING);
    return float4(least + nudge, max(least, most) - nudge) / float4(size, size);
}

[shader("vertex")]
Varyings vertex_main(uint index: SV_VulkanVertexID, uint instance: SV_VulkanInstanceID) {
    Corner corner = push.vertices[index];
    Sprite sprite = sprite_at(instance);
    uint width, height;
    textures[NonUniformResourceIndex(texture_slot(sprite.texture))].GetDimensions(width, height);
    float2 size = float2(width, height);
    float4x4 transform = transform_at(instance);
    float3 shift = float3(0.0);
    if ((sprite.flags & SNAP) != 0) {
        shift = snapped(transform, sprite.top_left, sprite.bottom_right, size);
    }
    float4 world = mul(transform, float4(corner.position, 1.0)) + float4(shift, 0.0);
    Varyings out;
    out.position = mul(push.clip_from_world, world);
#if defined(CUT)
    uint shown_width, shown_height;
    textures[NonUniformResourceIndex(texture_slot(sprite.before_texture))]
        .GetDimensions(shown_width, shown_height);
    float2 before_size = float2(shown_width, shown_height);
    // Its own transform for an untracked sprite, so it moves only with the view. Each draw of the
    // frame's has no other: `push.previous` reads its own.
    float4x4 before = (sprite.flags & UNTRACKED) != 0 ? transform : sprite.before;
    float3 was = mul(before, float4(corner.position, 1.0)).xyz;
    if ((sprite.flags & SNAP) != 0) {
        was += snapped(before, sprite.before_top_left, sprite.before_bottom_right, before_size);
    }
    out.moved = world.xyz - was;
    out.before_uv = lerp(sprite.before_top_left, sprite.before_bottom_right, corner.uv);
    out.before_inside = inside_of(sprite.before_top_left, sprite.before_bottom_right, before_size);
    out.before_tex_size = before_size;
#endif
    Frame frame = *push.frame;
    out.fog = fog_at(frame, world.xyz);
    out.uv = lerp(sprite.top_left, sprite.bottom_right, corner.uv);
    out.quad = corner.uv;
    out.inside = inside_of(sprite.top_left, sprite.bottom_right, size);
    out.tex_size = size;
    out.instance = instance;
    out.id = id_at(instance);
    out.world = world.xyz;
    float3x3 turn = (float3x3)transform;
    float3 across = mul(turn, float3(1.0, 0.0, 0.0));
    float3 up = mul(turn, float3(0.0, 1.0, 0.0));
    float3 out_of = mul(turn, float3(0.0, 0.0, 1.0));
    // A mirroring transform's +Z is still the face's normal, and its bitangent is its +Y.
    float mirrored = dot(cross(across, up), out_of) < 0.0 ? -1.0 : 1.0;
    out.normal = normalize(cross(across, up)) * mirrored;
    out.tangent = float4(normalize(across), mirrored);
    return out;
}

// Band-limited pixel-art coordinates for a nearest sampler (`(sampler_index & 1u) != 0`): keeps
// texel interiors on texel centers while ramping smoothly across one screen pixel at each texel
// boundary, transitioning to standard linear/mip filtering on minification (`fw >= 1`). Uses
// unclamped `uv`'s gradients so the footprint holds at a rectangle's outermost half-texel.
struct SharpCoord {
    float2 uv;
    float2 base;
    float2 t;
    // True when both axes are magnified (`fw < 1`, guaranteed mip 0) under a nearest sampler.
    bool magnified;
};

SharpCoord sharp_coord(float2 uv, float4 inside, float2 size, uint sampler_index) {
    SharpCoord c;
    c.base = float2(0.0);
    c.t = float2(0.0);
    c.magnified = false;
    if ((sampler_index & 1u) == 0u) {
        c.uv = clamp(uv, inside.xy, inside.zw);
        return c;
    }
    float2 p = uv * size;
    float2 dx = ddx(p);
    float2 dy = ddy(p);
    float2 fw = clamp(sqrt(dx * dx + dy * dy), float2(1.0e-5), float2(1.0));
    float2 box_p = p - 0.5;
    float2 base = floor(box_p);
    float2 f = box_p - base;
    float2 t = saturate((f - 0.5) / fw + 0.5);
    // Recover the exact outermost texel centers without `inside_of`'s `ROUNDING` nudge: a linear
    // sampler nudged inward by 1/256 would blend 1/256 of the neighbor into the outermost texel.
    float2 least_center = round(inside.xy * size - 0.5) + 0.5;
    float2 most_center = round(inside.zw * size - 0.5) + 0.5;
    c.uv = clamp(base + 0.5 + t, least_center, most_center) / size;
    c.base = base;
    c.t = t;
    c.magnified = all(fw < 1.0);
    return c;
}

// Isotropic mip level for `size`-texel sprite sampling from gradients `across` and `down`.
// Sub-rectangles of a sheet clamp to mip 1 so `gutter >= 2` baked sheets never bleed across
// cells at any zoom on any GPU, while whole-texture and tiled sprites use the full chain.
float sprite_lod(float2 top_left, float2 bottom_right, float2 size, float2 across, float2 down) {
    float2 dpx = across * size;
    float2 dpy = down * size;
    float lod = 0.5 * log2(max(max(dot(dpx, dpx), dot(dpy, dpy)), 1.0));
    float2 least = min(top_left, bottom_right);
    float2 most = max(top_left, bottom_right);
    bool sub_rect = all(least >= 0.0) && all(most <= 1.0) && any((most - least) < 1.0 - 1.0e-5);
    return sub_rect ? min(lod, 1.0) : lod;
}

// How far each of four taps goes along a pixel's `step` in a texture of `size` texels, for the taps
// to cover the pixel at mip 1: none where it spans two texels or fewer, which one tap covers.
float2 tap_reach(float2 step, float2 size) {
    float texels = max(length(step * size), 1e-6);
    return step * clamp(0.5 - 1.0 / texels, 0.0, 0.25);
}

// The mean of four taps about `uv`, each `across` and `down` off it to one side or the other, in
// `inside`. Premultiplied where `by_alpha`, like the sheet's mipmaps.
float4 four_taps(Texture2D texture, SamplerState sampler, float2 uv, float4 inside, float2 across,
                 float2 down, float lod, bool by_alpha) {
    float4 sum = 0.0;
    [ForceUnroll]
    for (uint i = 0; i < 4; ++i) {
        float2 tap = uv + ((i & 1) != 0 ? across : -across) + ((i & 2) != 0 ? down : -down);
        float4 c = texture.SampleLevel(sampler, clamp(tap, inside.xy, inside.zw), lod);
        sum += by_alpha ? float4(c.rgb * c.a, c.a) : c;
    }
    return by_alpha ? float4(sum.rgb / max(sum.a, 1e-8), sum.a * 0.25) : sum * 0.25;
}

// Samples `texture` at `c.uv` with the linear sampler matching `sampler_index`'s wrap mode
// (`sampler_index & ~1u`: Linear/Nearest pairs in gg-gpu's bindless.rs). On magnified nearest
// silhouette edges (`0 < alpha < 1`), re-blends the 4 bracketing mip-0 texels in premultiplied
// alpha so transparent neighbors never bleed dark or garbage RGB into the rim. Held to mip 1 by
// `sprite_lod`, a pixel of `across` by `down` that spans more than two texels takes four taps
// within its cell, or it would skip texels and sparkle as it moves.
float4 sample_sprite(Texture2D texture, uint sampler_index, SharpCoord c, float4 inside,
                     float2 size, float lod, float2 across, float2 down) {
    SamplerState linear_sampler = samplers[NonUniformResourceIndex(sampler_index & ~1u)];
    if (lod == 1.0) {
        return four_taps(texture, linear_sampler, c.uv, inside, tap_reach(across, size),
                         tap_reach(down, size), lod, true);
    }
    float4 color = texture.SampleLevel(linear_sampler, c.uv, lod);
    if (c.magnified && color.a > 0.0 && color.a < 1.0) {
        SamplerState nearest_sampler = samplers[NonUniformResourceIndex(sampler_index)];
        float2 uv00 = clamp((c.base + 0.5) / size, inside.xy, inside.zw);
        float2 uv11 = clamp((c.base + 1.5) / size, inside.xy, inside.zw);
        float4 c00 = texture.SampleLevel(nearest_sampler, uv00, 0.0);
        float4 c10 = texture.SampleLevel(nearest_sampler, float2(uv11.x, uv00.y), 0.0);
        float4 c01 = texture.SampleLevel(nearest_sampler, float2(uv00.x, uv11.y), 0.0);
        float4 c11 = texture.SampleLevel(nearest_sampler, uv11, 0.0);
        float4 pm0 = lerp(float4(c00.rgb * c00.a, c00.a), float4(c10.rgb * c10.a, c10.a), c.t.x);
        float4 pm1 = lerp(float4(c01.rgb * c01.a, c01.a), float4(c11.rgb * c11.a, c11.a), c.t.x);
        float4 pm = lerp(pm0, pm1, c.t.y);
        color = pm.a > 0.0 ? float4(pm.rgb / pm.a, pm.a) : float4(0.0);
    }
    return color;
}

struct SampledSprite {
    SharpCoord coord;
    float2 across;
    float2 down;
    float lod;
    float4 texel;
};

#if !defined(CUT) && !defined(KEPT)
// A pixel spanning more than two texels takes four taps within its cell. The gutters protect
// mip 1, but deeper levels can include unrelated cells. At two texels per pixel the taps meet.
// Average premultiplied, like the sheet's mipmaps.
float4 tile_sample(Texture2D sheet, float2 uv, float4 inside, float2 radius, float lod) {
    SamplerState linear = samplers[LINEAR_CLAMP];
    if (all(radius == 0.0)) {
        return sheet.SampleLevel(linear, clamp(uv, inside.xy, inside.zw), lod);
    }
    return four_taps(sheet, linear, uv, inside, float2(radius.x, 0.0), float2(0.0, radius.y), lod,
                     true);
}

// Only opaque samples of the same sheet join. The sprite covering the pixel center keeps its ID.
float4 tile_at(Texture2D sheet, Sprite cell, float2 quad, float2 size, float2 radius, float lod) {
    float4 inside = inside_of(cell.top_left, cell.bottom_right, size);
    float2 uv = lerp(cell.top_left, cell.bottom_right, saturate(quad));
    float4 color = tile_sample(sheet, uv, inside, radius, lod) * cell.color;
    if ((cell.flags & CORNER_LIGHT) != 0) {
        color.rgb *= cornered(cell, saturate(quad));
    }
    return color;
}

// At a bright step a sliver of an emissive tile can light a whole dark pixel. Ease
// that last sliver out with a tent filter. Both filters split a centered join equally.
float3 tile_join(float3 a, float3 b, float reach) {
    float3 contrast = abs(a - b);
    float bright = saturate(max(contrast.x, max(contrast.y, contrast.z)) - 1.0);
    float box = max(reach - 0.5, 0.0);
    float tent = 0.5 * reach * reach;
    return lerp(a, b, lerp(box, tent, bright));
}

// Two bits per horizontal stride let a tile skip an object standing on it. push.draw bounds
// all neighbor reads even if drawing kept only a prefix of the slots.
float4 tile_row(Texture2D sheet, Sprite cell, uint slot, float2 quad, float2 size, float2 radius,
                float lod, float reach) {
    float4 color = tile_at(sheet, cell, quad, size, radius, lod);
    bool left = quad.x < 0.5;
    uint stride = (cell.flags >> (left ? 8 : 10)) & 3u;
    uint other = left ? slot - stride : slot + stride;
    if (reach > 0.0 && stride != 0 && other < push.draw) {
        Sprite adjacent = sprite_at(other);
        if ((adjacent.flags & TILE) != 0 && adjacent.texture == cell.texture) {
            float2 at = float2(left ? 1.0 : 0.0, quad.y);
            float4 side = tile_at(sheet, adjacent, at, size, radius, lod);
            if (side.a == 1.0 && color.a == 1.0) {
                color.rgb = tile_join(color.rgb, side.rgb, reach);
            }
        }
    }
    return color;
}

// Integrate a straight-down pixel across the actual cells it straddles. Each axis reaches at
// most one neighboring cell. link_tiles stores the row strides in two 10-bit fields.
float4 tile_color(Sprite cell, Varyings input, float2 pixel) {
    Texture2D sheet = textures[NonUniformResourceIndex(texture_slot(cell.texture))];
    float2 size = input.tex_size;
    float2 span = pixel * abs(cell.bottom_right - cell.top_left);
    float lod = sprite_lod(cell.top_left, cell.bottom_right, size, float2(span.x, 0.0),
                           float2(0.0, span.y));
    float2 radius = min(0.25 * span, 0.5 * max(span - 2.0 / size, 0.0));
    float2 quad = input.quad;
    float2 reach = saturate(1.0 - min(quad, 1.0 - quad) / max(pixel, 1e-8));
    uint slot = input.instance;
    float4 color = tile_row(sheet, cell, slot, quad, size, radius, lod, reach.x);
    bool above = quad.y < 0.5;
    uint stride = (cell.flags >> (above ? 12 : 22)) & 1023u;
    uint other = above ? slot - stride : slot + stride;
    if (reach.y > 0.0 && stride != 0 && other < push.draw) {
        Sprite adjacent = sprite_at(other);
        if ((adjacent.flags & TILE) != 0 && adjacent.texture == cell.texture) {
            float2 at = float2(quad.x, above ? 1.0 : 0.0);
            float4 row = tile_row(sheet, adjacent, other, at, size, radius, lod, reach.x);
            if (row.a == 1.0 && color.a == 1.0) {
                color.rgb = tile_join(color.rgb, row.rgb, reach.y);
            }
        }
    }
    return color;
}
#endif

// Samples `sprite`'s base texture at `input.uv` with `push.frame.mip_bias`. Shared by `shown` and
// `shadow_main` so cut-out depth prepasses under `EQUAL` reuse discard the exact same pixels,
// including magnified nearest-filtered silhouettes.
SampledSprite sample_main(Sprite sprite, Varyings input) {
    // A draw's sprites sample their own textures, so the index can differ across it. Sampling
    // decodes sRGB to linear.
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(sprite.texture))];
    // Before any branch, so derivatives hold across 2x2 quads and lit maps sample at the same mip.
    float bias = push.frame.mip_bias;
    SampledSprite s;
    s.across = ddx(input.uv) * exp2(bias);
    s.down = ddy(input.uv) * exp2(bias);
    s.lod = sprite_lod(sprite.top_left, sprite.bottom_right, input.tex_size, s.across, s.down);
    s.coord = sharp_coord(input.uv, input.inside, input.tex_size, sampler_of(sprite));
    s.texel = sample_sprite(texture, sampler_of(sprite), s.coord, input.inside, input.tex_size,
                            s.lod, s.across, s.down);
    return s;
}

#if defined(CUT)
// How much TAA takes of this frame at the pixel, from 0 to 1, as what blends marks it: 1 where the
// texel `sprite` shows there differs from the one `before_texture` and `before_rect` show, or
// everywhere if it's `UNTRACKED`; else 0. `shown` is the pixel's color, not cut out, and `across`
// and `down` its texture coordinates' gradients. Colors within a 1,024th are the same, as a linear
// sampler's at the same place in the same texels.
float changed(Sprite sprite, Varyings input, SharpCoord before_c, float4 shown, float2 across,
              float2 down) {
    if ((sprite.flags & UNTRACKED) != 0) {
        return 1.0;
    }
    if (sprite.before_texture == sprite.texture && all(sprite.before_top_left == sprite.top_left)
        && all(sprite.before_bottom_right == sprite.bottom_right)) {
        return 0.0;
    }
    Texture2D texture = textures[NonUniformResourceIndex(texture_slot(sprite.before_texture))];
    float before_lod = sprite_lod(sprite.before_top_left, sprite.before_bottom_right,
                                  input.before_tex_size, across, down);
    float4 was = sample_sprite(texture, sampler_of(sprite), before_c, input.before_inside,
                               input.before_tex_size, before_lod, across, down)
        * sprite.color;
    bool same = was.a >= cutoff_of(sprite) && all(abs(was.rgb - shown.rgb) <= 1.0 / 1024.0);
    return same ? 0.0 : 1.0;
}
#endif

// Unit tangent-space normal from a UNORM normal map's XY at `uv` and mip `lod`.
float3 sample_unit_normal(Texture2D normals, SamplerState map_sampler, float2 uv, float lod) {
    float2 xy = normals.SampleLevel(map_sampler, uv, lod).xy * 2.0 - 1.0;
    float z = sqrt(saturate(1.0 - dot(xy, xy)));
    return normalize(float3(xy, z));
}

// Toksvig vMF variance 2 / κ added to GGX alpha squared for a mean of unit normals of squared
// length `r2` (matching gg-renderer's `widen_roughness`).
float toksvig_spread(float r2) {
    r2 = min(r2, 1.0);
    if (1.0 - r2 < 1.0e-6) {
        return 0.0;
    }
    if (r2 <= 0.0) {
        return 1.0;
    }
    return 2.0 * (1.0 - r2) / (sqrt(r2) * (3.0 - r2));
}

MarkedTargets shown(Varyings input) {
    Sprite sprite = sprite_at(input.instance);
#if !defined(CUT) && !defined(KEPT)
    float2 footprint = fwidth(input.quad);
    if ((sprite.flags & TILE) != 0 && push.frame.filter_tiles != 0) {
        float4 color = tile_color(sprite, input, footprint);
        if (color.a == 0.0 || split_away(push.frame.split, input.position)) {
            discard;
        }
        return marked(fogged(input.fog, color), input.id);
    }
#endif
#if defined(CUT)
    // Before any branch or discard, so `before_uv`'s derivatives hold across 2x2 quads.
    SharpCoord before_c =
        sharp_coord(input.before_uv, input.before_inside, input.before_tex_size,
                    sampler_of(sprite));
#endif
    SampledSprite base = sample_main(sprite, input);
    SharpCoord c = base.coord;
    float2 across = base.across;
    float2 down = base.down;
    float lod = base.lod;
    float raw_alpha = base.texel.a;
    float4 color = base.texel * sprite.color;
#if defined(CUT)
    // Writing depth, it loses early depth tests by discarding, as a masked model does.
    if (color.a < cutoff_of(sprite)) {
        discard;
    }
    MarkedTargets out;
    out.id = input.id;
    out.motion = float4(input.moved, changed(sprite, input, before_c, color, across, down));
    color.a = 1.0;
#else
    // Its ID would hide what's behind from picks. With no depth written, discarding keeps early
    // depth tests.
    if (color.a == 0.0 || split_away(push.frame.split, input.position)) {
        discard;
    }
    if ((sprite.flags & CUT_OUT) != 0) {
        if (color.a < cutoff_of(sprite)) {
            discard;
        }
        color.a = 1.0;
    }
#endif
    if ((sprite.flags & CORNER_LIGHT) != 0) {
        color.rgb *= cornered(sprite, input.quad);
    }
    if ((sprite.flags & LIT) == 0) {
#if defined(CUT)
        // Unfogged: the fog's pass fogs what's opaque.
        out.color = unlit_in_mode(push.frame.view_mode, color);
        out.lit = float4(0.0, 0.0, 0.0, 1.0);
        return out;
#else
        // Marked by its alpha, so TAA follows what it shows as it moves or animates.
        return marked(unlit_in_mode(push.frame.view_mode, fogged(input.fog, color)), input.id);
#endif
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
    material.specular = float3(1.0);
    material.glossiness = 0.0;
    material.transmission = 0.0;
    material.specular_factor = 1.0;
    material.ior = 1.5;
    // Keep sharp-bilinear filtering on opaque interiors, but fall back to nearest on the 1-px
    // silhouette rim so transparent (0, 0, 0, 0) neighbors never bend normals or roughness.
    bool rim = c.magnified && raw_alpha < 1.0;
    SamplerState map_sampler =
        samplers[NonUniformResourceIndex(rim ? sampler_of(sprite) : (sampler_of(sprite) & ~1u))];
    float2 map_uv = rim ? clamp(input.uv, input.inside.xy, input.inside.zw) : c.uv;
    float2 mapped = float2(0.0);
    float normal_spread = 0.0;
    if ((sprite.flags & NORMAL_MAP) != 0) {
        Texture2D normals = textures[NonUniformResourceIndex(texture_slot(sprite.normal_map))];
        if (c.magnified) {
            mapped = normals.SampleLevel(map_sampler, map_uv, lod).xy * 2.0 - 1.0;
        } else {
            // Equal-weight quincunx (center + 4 pixel-footprint corners) Toksvig filtering:
            // shift-invariant across sub-pixel motion and never drops variance to zero on a
            // centered 1-texel ridge (unlike 4 corners alone or quad-aligned ddx/ddy).
            float2 hx = 0.5 * across;
            float2 hy = 0.5 * down;
            float2 uv00 = clamp(map_uv - hx - hy, input.inside.xy, input.inside.zw);
            float2 uv10 = clamp(map_uv + hx - hy, input.inside.xy, input.inside.zw);
            float2 uv01 = clamp(map_uv - hx + hy, input.inside.xy, input.inside.zw);
            float2 uv11 = clamp(map_uv + hx + hy, input.inside.xy, input.inside.zw);
            float3 mean = 0.2
                * (sample_unit_normal(normals, map_sampler, map_uv, lod)
                   + sample_unit_normal(normals, map_sampler, uv00, lod)
                   + sample_unit_normal(normals, map_sampler, uv10, lod)
                   + sample_unit_normal(normals, map_sampler, uv01, lod)
                   + sample_unit_normal(normals, map_sampler, uv11, lod));
            float r2 = dot(mean, mean);
            normal_spread = toksvig_spread(r2);
            float3 unit = r2 > 1.0e-12 ? mean * rsqrt(r2) : float3(0.0, 0.0, 1.0);
            mapped = unit.xy;
        }
        material.flags = NORMAL_MAPPED;
    }
    // Rough, not metallic and unoccluded without a map.
    float4 surface = float4(1.0, 1.0, 0.0, 1.0);
    if ((sprite.flags & SURFACE_MAP) != 0) {
        Texture2D surfaces = textures[NonUniformResourceIndex(texture_slot(sprite.surface_map))];
        // Over the same texels as its color.
        surface.rgb = lod == 1.0
            ? four_taps(surfaces, map_sampler, map_uv, input.inside,
                        tap_reach(across, input.tex_size), tap_reach(down, input.tex_size), lod,
                        false).rgb
            : surfaces.SampleLevel(map_sampler, map_uv, lod).rgb;
    }
    // Loaded whole for its addresses, as model.slang's fragments load it.
    Frame whole = loadAligned<8>(push.frame);
    float occlusion = surface.r;
    uint2 pixel = uint2(input.position.xy);
    // A sprite that blends takes the sky's specular by the split sum, as model.slang's do.
    bool taps = false;
#if defined(CUT)
    // The view's ambient occlusion is of the opaque depth, which it's part of.
    occlusion = ambient(push.frame, pixel, occlusion);
    taps = true;
#endif
    float3 view = normalize(push.frame.eye.xyz - input.world * push.frame.eye.w);
    float3 geometric = geometric_normal(input.normal, view, input.normal);
    float base_roughness = roughness_of(material, surface);
    float base_alpha = base_roughness * base_roughness;
    float roughness = sqrt(sqrt(saturate(base_alpha * base_alpha + normal_spread)));
    bool is_lit;
    float4 shaded = lit(push.frame, whole.lights, whole.lamps, whole.coat, material, input.world,
                        geometric, input.normal, input.tangent, true, color, surface, roughness,
                        mapped, occlusion, float3(0.0), float4(0.0), pixel, taps, false, surface.r,
                        0.0, is_lit);
    float v = is_lit ? 1.0 : 0.0;
#if defined(CUT)
    out.color = shaded;
    out.lit = float4(v, v, v, 1.0);
    return out;
#else
    MarkedTargets out = marked(fogged(input.fog, shaded), input.id);
    out.lit = float4(v, v, v, saturate(out.color.a));
    return out;
#endif
}

[shader("fragment")]
MarkedTargets fragment_main(Varyings input) {
    return shown(input);
}

[shader("fragment")]
Targets canvas_main(Varyings input) {
    return through(shown(input));
}

#if defined(CUT)
// A cut sprite's shadow and depth prepass: none below its cutoff, where `shown` draws nothing.
[shader("fragment")]
void shadow_main(Varyings input) {
    Sprite sprite = sprite_at(input.instance);
    // Sampled and biased identically to `shown`, so `EQUAL` depth reuse sees the exact same holes.
    float alpha = sample_main(sprite, input).texel.a * sprite.color.a;
    if (alpha < cutoff_of(sprite)) {
        discard;
    }
}
#endif
