// What the engine's mesh shaders share, included by sprite.slang, circle.slang, line.slang,
// shading.slang and clusters.slang: the bindless set, the quad's corners, the frame's data, what
// the view shows in place of its light, the push constants and what fragments return. Each struct
// matches its Rust one field for field:
// - `Corner`: `Corner` in src/sprite.rs.
// - `Light`: `GpuLight` in src/light.rs.
// - `LampFace`: `GpuFace` in src/lamps.rs.
// - `Material`: `Entry` in src/model.rs.
// - `Shadows`: `ShadowData` in src/shadow.rs.
// - `Clusters`: `ClusterData` in src/cluster.rs.
// - `Fog`: `FogData` in src/fog.rs.
// - `Aerial`: `AerialData` in src/atmosphere.rs.
// - `Reflected` and `ReflectionPlanes`: `ReflectionData` and `ReflectionPlanesData` in
//   src/reflections.rs.
// - `Behind`, `GlassFound` and `Split`: `BehindData`, `GlassData` and `SplitData` in
//   src/behind.rs.
// - `Probes`: `ProbesData` in src/bounce_light.rs.
// - `Push` and `Frame`: `Push` and `FrameData` in src/mesh/draw.rs.

#include "common.slang"

// The bindless set: cube textures, as the sky's prefiltered light is, through `cubes`; volumes, as
// the fog's is, through `volumes`; the sampler that compares depth, `COMPARISON_SAMPLER`, through
// `comparisons`.
[[vk::binding(0, 0)]] Texture2D textures[];
[[vk::binding(0, 0)]] TextureCube cubes[];
[[vk::binding(0, 0)]] Texture3D volumes[];
[[vk::binding(1, 0)]] SamplerState samplers[];
[[vk::binding(1, 0)]] SamplerComparisonState comparisons[];
// Monotonic texture handle -> physical bindless slot (or kind stand-in once removed).
[[vk::binding(3, 0)]] StructuredBuffer<uint> texture_slots;

// Resolves a monotonic `Texture` handle to its physical bindless slot, falling back to slot 0
// (WHITE) for handles past the table.
uint texture_slot(uint handle) {
    uint count, stride;
    texture_slots.GetDimensions(count, stride);
    return handle < count ? texture_slots[handle] : 0u;
}

struct Corner {
    float3 position;
    float2 uv;
};

// A light, as KHR_lights_punctual describes them.
struct Light {
    // In the world: a point's or a spot's.
    float3 position;
    // 0 for directional, 1 for point, 2 for spot.
    uint kind;
    // The way it shines, a unit vector in the world: a directional's or spot's.
    float3 direction;
    // 1 over the distance past which it lights nothing, or 0 for as far as its falloff takes it.
    float inverse_range;
    // Its linear RGB times its intensity, in lux for a directional light and candela for the rest.
    float3 color;
    // A spot's cosine from its direction is scaled, then offset, by these, then clamped to 0 to 1
    // and squared; 0 and 1 for the rest.
    float angle_scale;
    float angle_offset;
    // The radius of the sphere a point or spot shines from, or half the angle a directional light's
    // disk spans, in radians. 0 for a light of no size.
    float size;
    // The first of its shadow's tiles in `Frame::lamps`, with `LAMP_CUBE` set for six, or
    // `NO_LAMP_SHADOW`: always for a directional light, whose shadows are `Frame::shadows`.
    uint shadow;
};

// `Light::shadow` of a light without tiles, and its bit for the six faces of a cube: `NONE` and
// `CUBE` in src/lamps.rs.
static const uint NO_LAMP_SHADOW = 0xFFFFFFFF;
static const uint LAMP_CUBE = 0x80000000;

// A tile of a point or spot light's shadow map (src/lamps.rs). A point `off` from `place` falls at
// `float2(dot(right, off), dot(down, off)) / (dot(ahead, off) * spread)` in the tile, -1 to 1, at
// depth `LAMP_NEAR / dot(ahead, off)`, nearer the light larger. The tile goes on 8 texels past its
// face's sides.
struct LampFace {
    float3 right;
    // World units a texel spans, per unit along `ahead`.
    float texel;
    float3 down;
    // How much of the shadow shows, 0 to 1.
    float strength;
    float3 ahead;
    // The tile's first cell of the atlas, across then down, and its side in cells, a byte each. Then
    // 1 to read the atlas with what moves drawn over it, else 0.
    uint tile;
    // Where the light was as the tile was drawn: not where it is, while it waits for its turn.
    float3 place;
    float spread;
};

// `NEAR` in src/lamps.rs: a tile's depth is this over the distance along its axis.
static const float LAMP_NEAR = 1.0 / 256.0;
// `CELL` in src/lamps.rs: the atlas's texels a cell.
static const float LAMP_CELL = 64.0;

// A model's material, as glTF's metallic-roughness materials describe them, or
// KHR_materials_pbrSpecularGlossiness's.
struct Material {
    // Linear RGBA, alpha not multiplied in: a specular-glossiness material's diffuse color.
    float4 base_color;
    // Linear RGB, 1 of which shows as `Frame::emission_shown`.
    float3 emissive;
    // A metallic-roughness material's, 0 for the other.
    float metallic;
    float roughness;
    float normal_scale;
    float occlusion_strength;
    // The alpha below which the masked shader discards.
    float cutoff;
    // 1 if it's unlit, 2 if it has a normal map, 4 if it's a specular-glossiness material, 8 if it
    // blends, 16 if its glass is a solid's (shading.slang's `SOLID`), and 32 if its clearcoat has a
    // normal map: 8 only paths traced read.
    uint flags;
    // Each texture's index and its sampler's: base color, metallic-roughness (or
    // specular-glossiness), normal, occlusion and emissive maps.
    uint2 textures[5];
    // A specular-glossiness material's specular color, linear RGB, and glossiness. For the other,
    // KHR_materials_specular's color, which its dielectric reflects head-on, taken as white by
    // shaders of materials without layers (dielectric.slang's `CoatColor`), and 0.
    float3 specular;
    float glossiness;
    // The share of its dielectric's diffuse light passing through: glass's, straight through a thin
    // wall, or refracted into a solid. 0 for an unlit material.
    float transmission;
    // How strongly a metallic-roughness material's dielectric reflects, KHR_materials_specular's
    // factor: its Fresnel, head-on and at grazing, times this, from 0, none, to 1. 1 for a
    // specular-glossiness material.
    float specular_factor;
    // The index of refraction of its dielectric and its glass, KHR_materials_ior's.
    float ior;
    // What a solid's glass absorbs per world unit, linear RGB, by Beer and Lambert's law: light
    // that travels x through it keeps exp(-absorption x). 0 for the others.
    float3 absorption;
    // The share of it a clearcoat covers, KHR_materials_clearcoat's factor: 0 for none, as an unlit
    // material's is. Then the clearcoat's roughness, and its normal map's scale (clearcoat.slang).
    float clearcoat;
    float clearcoat_roughness;
    float clearcoat_normal_scale;
    // Its textures, each its index in 28 bits and its sampler's in the top 4: its factor's in red,
    // its roughness's in green, and its normal map, bent by where `flags` holds 32.
    uint clearcoat_textures[3];
    // Its sheen's color, KHR_materials_sheen's, linear RGB, 0 for none, as an unlit material's is,
    // and roughness. Then its color's texture and its roughness's, in alpha, each as the
    // clearcoat's are (cloth.slang).
    float3 sheen;
    float sheen_roughness;
    uint sheen_textures[2];
    // The texture of its normal map's spread, as the clearcoat's are, or 0 for none
    // (shading.slang's `mapped_spread`).
    uint normal_spread;
    // The share of its diffuse light it lets through to its other side,
    // KHR_materials_diffuse_transmission's factor: 0 for none, as an unlit material's is. Then that
    // light's color, linear RGB, and the factor's texture, in alpha, and the color's, each as the
    // clearcoat's are (shading.slang's `let_through`).
    float translucency;
    float3 translucent_color;
    uint translucent_textures[2];
};

static const uint CASCADES = 4;
// The cascades' shadow maps, and the one past their reach: `MAPS` in src/shadow.rs.
static const uint MAPS = CASCADES + 1;

// A directional light's shadows, in cascades, each a shadow map, nearest the view first, then in a
// map past them: boxes in the light's space round spheres holding slices of the view's depth.
struct Shadows {
    // From the world to the light's space, its -Z the way the light shines.
    float4x4 light_from_world;
    // Each cascade's sphere's center in the light's space and 1 over its radius: `p` there is at
    // `(p - center) / radius` in the box the cascade shadows, -1 to 1. X and Y, the Y negated,
    // take it across and down the map, and Z to its depth, each as `Frame::shadow_places` says.
    // The map past the cascades holds no point where the view ends within their reach.
    float4 cascades[MAPS];
    // How far a point `p` is past the view's near side: `dot(view_depth.xyz, p) + view_depth.w`.
    float4 view_depth;
    // The U and V of each of `passing`'s maps at its cascade's sphere's center, two cascades to a
    // vector: a point's are those plus its offset as `Frame::shadow_places` places it.
    float4 passing_at[2];
    // Each shadow map, in the bindless set, sampled by `COMPARISON_SAMPLER`.
    uint maps[MAPS];
    // The light that casts them, by its index among the frame's, or 0xFFFFFFFF for none.
    uint light;
    // How far past the view's near side each map's slice ends. The last cascade's is the light's
    // reach.
    float ends[MAPS];
    // The texels across and down each map.
    float map_size;
    // Each cascade's map of what glass lets through, half its shadow map's texels each way, in the
    // bindless set: model.slang's `passing_main` draws it, shading.slang's `passed_through` reads
    // it. `NO_PASSING` where glass doesn't cast.
    uint passing[CASCADES];
};

// World-space light grid (`16 × 8 × 16 = 2048` cells, 4-word header) appended after the view
// clusters in the same buffer for off-frustum RT reflection hits (`clusters.slang`, `trace.slang`).
static const uint WORLD_GRID_X = 16;
static const uint WORLD_GRID_Y = 8;
static const uint WORLD_GRID_Z = 16;
static const uint WORLD_GRID_CELLS = WORLD_GRID_X * WORLD_GRID_Y * WORLD_GRID_Z;
static const uint WORLD_GRID_HEADER = 4;

// The view's clusters for the frame's lights, binned by clusters.slang and found by shading.slang's
// `cluster`: `across` by `down` tiles, each cut into `slices` by depth.
struct Clusters {
    // How many of the frame's lights, the first, light everywhere, unbinned: directional lights and
    // those without a range. The rest are binned.
    uint everywhere;
    // Max binned light indices stored per cluster (at most 128). 0 without clusters, where
    // fragments shade by every light.
    uint words;
    // Where, in words from the lights' address, `(uint*)lights`, each cluster's kept light count
    // (`0..=words`) starts, followed by each cluster's `words` sorted shader light indices, by
    // index `(slice * down + y) * across + x`. They follow the lights in one buffer, through one
    // address: AMD's driver (25.10.30) drops the address of a second pointer read from memory, as a
    // fragment's loops over a cluster's lights read them, and reads through the index alone.
    uint bits;
    // A point `p`'s tile across and down from the view's top left, and its depth ahead of the view:
    // `dot(x, q) / dot(w, q)`, `dot(y, q) / dot(w, q)` and `dot(depth, q)`, `q = float4(p, 1.0)`.
    float4 x;
    float4 y;
    float4 w;
    float4 depth;
    // Its slice, from that depth: `log2(depth) * slice_scale + slice_bias` with perspective,
    // `depth * slice_scale + slice_bias` without, the last taking what's past it.
    float slice_scale;
    float slice_bias;
    uint perspective;
    uint across;
    uint down;
    uint slices;
    // Word offset from `(uint*)lights` to the world-space light grid's 4-word header
    // (`grid_origin.xyz`, `inv_cell_size`), followed by `WORLD_GRID_CELLS` counts and index lists;
    // 0 when no world-space light grid is built.
    uint world_offset;
};

// The view's height fog (fog.slang): densest low down, thinning exponentially with height, lit
// from all around and by the sun, and within its volume's reach read from the volume's sums,
// where lamps light it too.
struct Fog {
    // The ambient light it scatters toward the eye, exposed; with a sky, times the sky's
    // `irradiance` the way the eye looks.
    float3 ambient;
    // Its extinction, per unit of the world, at `height`; 0 without fog.
    float density;
    // The sun's light it scatters toward the eye, exposed, before its phase function.
    float3 sun;
    // How fast it thins with height: its density at `height + h` is `density * exp(-falloff * h)`.
    float falloff;
    // The way toward the sun, a unit vector.
    float3 to_sun;
    float height;
    // How far from the eye it starts.
    float start;
    // The least share of the light from behind it that it lets through: 1 less its most opacity.
    float least;
    // Henyey-Greenstein's g, for the sun's light, from 0 up to 1.
    float anisotropy;
    // What `sun` is scaled by where the sun's shadows aren't taken: outside the volume.
    float sun_share;
    // From the world to clip space, unjittered: where a point falls among the volume's froxels.
    float4x4 clip_from_world;
    // The volume's sums, a bindless `Texture3D` of froxels: in each, the light scattered toward the
    // eye and the share let through, from the eye to the froxel's far side. 0 for no volume, and in
    // every pass but those that sample it.
    uint sums;
    // How far from the eye the volume reaches.
    float reach;
    // Where a distance falls among the slices: fog.slang's `volume_depth`.
    float near;
    float depth_scale;
    // The share of the light reaching it that it scatters toward the eye, exposed: its color
    // times the exposure. The volume's lamps are lit by it.
    float3 scattered;
    // The light from all around at the volume's far slice over the open sky's, blended over
    // frames: a bindless 2D `Texture2D` read past `reach`, or 0 for open sky (1.0).
    uint far_sky;
};

// The atmosphere's aerial perspective, as aerial.slang reads it.
struct Aerial {
    // From the world to clip space, unjittered, where a point falls among the froxels.
    float4x4 clip_from_world;
    // The froxels, bindless, their slices side by side.
    uint texture;
    // What their light is multiplied by before the exposure: the sun's illuminance; 0 without an
    // atmosphere.
    float luminance;
};

// The view's reflections, as reflections.slang traces them and shading.slang's `reflection` reads
// them.
struct Reflected {
    // A bindless texture of the view's size padded to whole texels of its last level, in levels:
    // each pixel's mirror-ray light, exposed and `reflection_compressed`, times its trust, and the
    // trust in alpha; each level the binomial mean of the 4 by 4 under it. 0 without them, and in
    // every pass but those shading the view. Where `ReflectionPlanes::planes` is 0, the view's size
    // in one level: each lobe's light as resolve.slang averages it, exposed, times its trust.
    uint colors;
    // A bindless texture like `colors`: each pixel's normal in the view, 0 where nothing opaque is,
    // and in alpha how far its reflection spreads, in pixels per unit of the lobe angle's tangent,
    // times its trust. Where `ReflectionPlanes::planes` is 0, each pixel's lobe, that `colors`
    // averages there, as lobe.slang keeps a surface; or where the view shows rays, each ray's light
    // times its trust. The pass that finds the normals gets no texture, but 1 where rays will spread
    // over lobes.
    uint surfaces;
    // The roughness past which a surface takes the sky's specular light alone. The pass that finds
    // the normals reads it too, before there are `colors`.
    float max_roughness;
};

// Light, 0 or more, as `Reflected::colors` holds it: reversibly tonemapped, so that each texel a
// blur averages adds at most 1 and one hot pixel can't light a whole level's texel (Karis, "High
// Quality Temporal Supersampling", 2014). Each channel stays below 1.
float3 reflection_compressed(float3 light) {
    return light / (1.0 + max(light.r, max(light.g, light.b)));
}

// The light `reflection_compressed` took to `compressed`, or a mean of such. Past half-float's
// last step below 1, at most 2048.
float3 reflection_expanded(float3 compressed) {
    float most = max(compressed.r, max(compressed.g, compressed.b));
    return compressed / max(1.0 - most, 1.0 / 2048.0);
}

// The reflections' plane-distance pyramid and per-pixel unprojection, as reflections.slang writes
// it and shading.slang's `reflection` reads it. All 0 without reflections, and in every pass
// except those shading the view.
struct ReflectionPlanes {
    // Per-pixel view-space scale and offset: `((pixel + 0.5) * view_mul + view_add) * depth`.
    float2 view_mul;
    float2 view_add;
    // Bindless `rg32f` texture matching `Reflected::colors`'s size and levels: each texel holds
    // the binomial mean of `(coverage, coverage / depth)`. 0 without reflections, and where rays
    // spread over their lobes.
    uint planes;
    uint _pad;
};

// The most levels of the view's colors behind glass: `LEVELS` in src/behind.rs.
static const uint BEHIND_LEVELS = 7;

// What glass reads of the view behind it (refraction.slang), in the pass that draws it. All 0 in
// every other pass.
struct Behind {
    // From Vulkan's clip space to the world's: the inverse of the draws' `clip_from_world`, which
    // takes a depth read back to its point.
    float4x4 world_from_clip;
    // Bindless textures of the view as drawn before glass, at the view's size: its colors, in
    // levels each half the last, the binomial mean of the 4 by 4 under it; and its depth, as drawn
    // (behind.slang). `levels` is 0 for none.
    uint colors[BEHIND_LEVELS];
    uint levels;
    uint depth;
    // Bindless textures of the nearest back faces of solids' glass that bends light, drawn alone:
    // their depth, and their normals in the world, facing out of the solid. 0 for none.
    uint backs;
    uint back_normals;
    // How far behind what the view's depth shows a ray may pass and still find it, in world units.
    float thickness;
};

// What glass finds past what `Behind` holds, in the pass that draws it, as bindless textures at the
// view's size. All 0 in every other pass, and each where the frame doesn't draw it.
struct GlassFound {
    // What the solids' glass past `Behind::backs` takes of the light behind it, straight along the
    // view's way (model.slang's `beyond_main`).
    uint beyond;
    // What the view's nearest glass reflects off the view, by a mirror ray a pixel
    // (glass_rays.slang): the light found, compressed (`reflection_compressed`), times its trust,
    // and that trust; the rays' surfaces, whose lengths past 1 are the shares of the rays that
    // found the sky; and that glass's depth.
    uint traced;
    uint traced_surfaces;
    uint front;
};

// Which side of the view's nearest glass a pass draws of what blends, `Split::side`: all of it,
// only what's behind the glass, or only what isn't.
static const uint SPLIT_WHOLE = 0;
static const uint SPLIT_BEHIND = 1;
static const uint SPLIT_IN_FRONT = 2;

// Where what blends splits at the view's nearest glass, as `split_away` reads it: what's behind
// the glass draws before it, which then covers it, and the rest after it. All 0 in every pass but
// those two.
struct Split {
    // A bindless texture of the view's size: the depth of the nearest glass, either face, drawn
    // alone. 0, as far as depth goes, where there's none.
    uint depth;
    // Which side the pass draws, by the `SPLIT_` constants.
    uint side;
};

// The most lights a frame holds, `MAX_LIGHTS` in src/cluster.rs, and a cluster's list. Loops over
// them end there, whatever a count reads as: one that doesn't end hangs the GPU, and macOS with it.
static const uint MOST_LIGHTS = 4096;
static const uint MOST_IN_CLUSTER = 128;

// How many cascades of bounce light's probes there are, and the probes across, up and deep in
// each: `CASCADES` and `PROBES` in src/bounce_light.rs.
static const uint3 PROBES = uint3(24, 12, 24);
static const uint PROBE_CASCADES = 4;

// Bounce light's probes round what the view shows nearest, as bounce.slang reads them. All 0 for
// none, as in every pass but those that shade lit draws and those that trace the probes.
struct Probes {
    // Each cascade's first probe, in the frame's space, and the units between neighboring probes
    // in W: 0 for an inactive cascade.
    float4 corners[PROBE_CASCADES];
    // Each cascade's toroidal wrap origin in [0, PROBES), and its image cascade slot (0..2) in W.
    uint4 wraps[PROBE_CASCADES];
    // Bindless sampled textures: irradiance (0 = bounce light inactive), distances and states.
    uint irradiance;
    uint distances;
    uint states;
    // Bit 0: has_sky. Bit 1: mature_only (hide warming probes in view shading once a reset's are warm).
    uint flags;
};

// What every draw's shader may read of the frame.
struct Frame {
    // Where the view sees from, in the world.
    float3 camera;
    // The time the view shows, in seconds.
    float time;
    // What lit shading multiplies light by.
    float exposure;
    uint light_count;
    Light* lights;
    // Every model's material, by the index a draw's parameters carry.
    Material* materials;
    // Where lit shading sees from: the camera's position and 1 for a perspective, or the way back
    // toward it and 0 for an orthographic projection. The way to the eye from `p` is
    // `eye.xyz - p * eye.w`.
    float4 eye;
    // The sky's equirectangular image, bindless, shown behind the world. 0 under an atmosphere,
    // which the view draws from its own tables; the light below is then the atmosphere's.
    uint sky;
    // The sky's prefiltered light, bindless cubes: `irradiance`, over π, for Lambert's diffuse by
    // the normal; `specular` for GGX's by the reflection, `specular_levels` levels from roughness 0
    // to 1. `specular_levels` is 0 without a sky.
    uint irradiance;
    uint specular;
    uint specular_levels;
    // The split sum's table, bindless: by the view angle's cosine across and roughness down, GGX's
    // reflectance as F0's scale in red and its bias in green.
    uint brdf;
    // The luminance, in cd/m², that a sky texel of 1 stands for, before the exposure.
    float sky_luminance;
    // The shadows of one of its lights, if one casts them.
    Shadows shadows;
    Clusters clusters;
    // The view's ambient occlusion, bindless, of the view's size: in red, the share of ambient
    // light reaching each pixel, loaded at the fragment's pixel. 0 for none, which reads as 1.
    uint ambient_occlusion;
    // What the view shows in place of its light, numbered by the `VIEW_MODE_` constants below. 0,
    // `VIEW_MODE_LIGHT`, is its light, as games' shaders take it.
    uint view_mode;
    Fog fog;
    Aerial aerial;
    Reflected reflections;
    // What textures' levels are biased by, for a view rendered below its size: its pixels' log2
    // share, 0 at its size and -1 at half. So they keep the detail that the size it's shown at has.
    // 0 on the canvas.
    float mip_bias;
    // How far kept sprites are from where the tick before left them to where the latest did, 0 to
    // 1: src/kept_sprites.rs's `KeptSprite`.
    float alpha;
    // Under TAA, 1 more than which of 64 frames' noise turns the sky's specular taps (shading.slang's
    // `sky_lobe`). 0 without TAA, and outside the view's shading: the sky's specular is then the
    // split sum's.
    uint sky_noise;
    // Where each of `shadows`' cascades is in its map, which is kept from frame to frame. XY are
    // the map's UV at the sphere's center. A point `(x, y)` radii right and up from the center is
    // at that plus `(x, -y) * 0.5 * SPAN`, where `SPAN` is the sphere's share of the map's side,
    // 31/32 (shading.slang). The sum goes round the map's edges, as `COMPARISON_SAMPLER` wraps.
    // The depth of a point `z` radii toward the light from the center is `z * place.z + place.w`.
    float4 shadow_places[MAPS];
    // GGX's tables, by which lit shading scales GGX as Multiscatter GGX does and layers a
    // dielectric's specular over its diffuse: src/ggx_coat.rs's `GGX_E`, `GGX_E_AVG`, `GGX_COAT`
    // and `GGX_COAT_MEAN`, as ggx_albedo.slang and dielectric.slang read them.
    float* coat;
    // The cube the sky's light above is prefiltered from, bindless, each level averaging the one
    // before, and its texels a side at its first level: what the taps of the sky's specular light
    // read under TAA (shading.slang's `sky_lobe`). 0 without a sky, and outside the view's shading.
    uint radiance;
    uint radiance_size;
    Behind behind;
    Split split;
    Probes probes;
    ReflectionPlanes reflection_planes;
    // Cosine and sine of an image sky's rotation about +Y (`(1, 0)` when unturned or under an
    // atmosphere), for turning world directions into the unturned sky cube (`sky_way`).
    float2 sky_turn;
    // 1 under TAA when the unjittered camera moved from the last resolved frame (or has none yet),
    // 0 otherwise. Static tracked glass omits TAA reactive coverage while 0.
    uint camera_moved;
    // Whether a flat tile layer filters its colors across shared edges.
    uint filter_tiles;
    // The tiles of its lights' shadows that `Light::shadow` names.
    LampFace* lamps;
    // The atlases those tiles are in, bindless: what holds still, and that with what moves drawn
    // over it. Then their texels a side.
    uint2 lamp_maps;
    float lamp_size;
    // World units a pixel of the view spans, per unit of distance under perspective.
    float lamp_pixel;
    GlassFound glass;
    // The pixels drawn per pixel the view shows, each way: its render scale. 1 on the canvas.
    float drawn_scale;
    // The exposure an emission of 1 shows as 1 at: an emission over it is light, in cd/m².
    float emission_exposure;
    // What an emission of 1 shows as, `exposure` over `emission_exposure`.
    float emission_shown;
    // The image of how much of the sky shows to each of `probes` by direction, bindless
    // (bounce.slang's `sky_share`). 0 without bounce light, and in passes that neither shade the view,
    // find its occlusion nor shade what its reflections find.
    uint sky_shares;
};

// What the view shows in place of its light, `Frame::view_mode`, numbered as `Channel` in
// src/view_mode.rs: 0 its light; below `VIEW_MODE_DIRECT_LIGHT`, an input of shading
// (shading.slang's `surface_in_mode`); from there, a part of its light; past
// `VIEW_MODE_BOUNCE_LIGHT`, what its `reflection` returns, as it says.
static const uint VIEW_MODE_LIGHT = 0;
static const uint VIEW_MODE_BASE_COLOR = 1;
static const uint VIEW_MODE_NORMAL = 2;
static const uint VIEW_MODE_VERTEX_NORMAL = 3;
static const uint VIEW_MODE_METALLIC = 4;
static const uint VIEW_MODE_ROUGHNESS = 5;
static const uint VIEW_MODE_OCCLUSION = 6;
static const uint VIEW_MODE_EMISSIVE = 7;
static const uint VIEW_MODE_SPECULAR_COLOR = 8;
static const uint VIEW_MODE_DIRECT_LIGHT = 9;
static const uint VIEW_MODE_SKY_LIGHT = 10;
static const uint VIEW_MODE_REFLECTION = 11;
static const uint VIEW_MODE_DIFFUSE_LIGHT = 12;
static const uint VIEW_MODE_SPECULAR_LIGHT = 13;
static const uint VIEW_MODE_BOUNCE_LIGHT = 14;
static const uint VIEW_MODE_TRACED_REFLECTION = 15;
static const uint VIEW_MODE_REFLECTION_RAYS = 16;

// What a color drawn unlit, as a sprite's, a circle's or a glyph's, shows where the view shows
// `view_mode`: itself as its light or its base color, and black for the rest, which it doesn't
// have, as an unlit material shows. Its alpha still covers what's behind.
float4 unlit_in_mode(uint view_mode, float4 color) {
    bool drawn = view_mode == VIEW_MODE_LIGHT || view_mode == VIEW_MODE_BASE_COLOR;
    return drawn ? color : float4(0.0, 0.0, 0.0, color.a);
}

// Whether a fragment at `position` of what blends lies on the side of the view's nearest glass
// that its pass doesn't draw (`Split`), so it discards. What's as near as the glass belongs in
// front of it. The engine's shaders that blend test it after sampling.
bool split_away(Split split, float4 position) {
    if (split.side == SPLIT_WHOLE) {
        return false;
    }
    float glass =
        textures[NonUniformResourceIndex(split.depth)].Load(int3(int2(position.xy), 0)).r;
    // Reversed, depth falls away from the view.
    bool behind = position.z < glass;
    return behind != (split.side == SPLIT_BEHIND);
}

// What the engine pushes for each instanced draw of a mesh of vertices `V`, whose instances take
// parameters `P`.
struct Push<V, P> {
    float4x4 clip_from_world;
    V* vertices;
    // Each instance's, from its own space to the world's.
    float4x4* transforms;
    // Each instance's: its entity's, or 0.
    uint2* ids;
    P* params;
    // The view's size in pixels.
    float2 view;
    Frame* frame;
    // For a draw of kept meshlets: the culling's draw in its first four, then each kept meshlet's
    // instance and index in the mesh.
    uint2* meshlets;
    // For their draw into the visibility buffer: its culling run and view pass, as `Push::draw` in
    // src/mesh/draw.rs says. For direct sprite draws, the number of instances.
    uint draw;
    // How many transforms past each instance's is its transform the frame before: 0 where the
    // engine has none, reading the instance's own.
    uint previous;
};

// How far a point `at` moves across a view of `view` pixels for each unit it goes along `way`, in
// pixels. Both are in clip space.
float2 shown_along(float4 at, float4 way, float2 view) {
    // Held off the camera's own plane, where it would move without end, or not at all.
    float w = abs(at.w) < 1e-3 ? 1e-3 : at.w;
    return (way.xy * w - at.xy * way.w) * (0.5 * view / (w * w));
}

// How many times its own size a flat shape can draw, to show at least a pixel wide, before it comes
// near enough the camera for perspective to stretch it across the view. 1 or less for one that
// comes that near by itself: how wide its middle shows says little of the rest.
//
// `middle` is its middle in clip space, and `deeper` how much farther from the camera each of its
// axes ends than it starts.
float room_to_grow(float4 middle, float2 deeper) {
    return middle.w / max(length(deeper), 1e-9);
}

// How far along each of a quad's axes the side it crosses has to move to end up a pixel further
// out, in shares of the axis, where the view shows the axes as `across` and `up`, in pixels. A
// shader that smooths its shape's edge over a pixel draws its quad that much past the shape, or the
// quad cuts off the edge's outer half.
//
// Seen nearly edge on, the axes run along each other, and a side moves out ever less by its axis.
// The sine of their angle is held, so the quad stays within 8 pixels of the shape.
float2 pixel_past(float2 across, float2 up) {
    float2 lengths = max(float2(length(across), length(up)), 1e-9);
    float sine = abs(across.x * up.y - across.y * up.x) / (lengths.x * lengths.y);
    return 1.0 / (lengths * max(sine, 0.125));
}

// The color, and the instance's ID, which picks read back.
struct Targets {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
};

// `Targets`, and for a shader that blends, how much it covers the pixel, as its motion's W. A
// blending pipeline keeps the motion's XYZ, which are what's opaque behind, and raises W to the
// most returned. TAA trusts the history of a pixel so marked less, because the history follows
// what's behind, not what blends over it (FSR 2's reactive mask). On lavapipe, whose pipelines can
// blend motion as they blend color (`GraphicsDesc::format` in gg-gpu says when), the XYZ fade
// toward 0 under what covers.
struct MarkedTargets {
    float4 color : SV_Target0;
    uint2 id : SV_Target1;
    float4 motion : SV_Target2;
    float4 lit : SV_Target3;
};

// `color` and `id`, marked as covering by `color`'s alpha, and unlit for auto-exposure metering.
MarkedTargets marked(float4 color, uint2 id) {
    MarkedTargets out;
    out.color = color;
    out.id = id;
    out.motion = float4(0.0, 0.0, 0.0, saturate(color.a));
    out.lit = float4(0.0, 0.0, 0.0, saturate(color.a));
    return out;
}

// `drawn`, as `marked` gives it, for the canvas's pass, which blends by `Blend::Through` in gg-gpu:
// its color times its alpha, and the share of what's under it that still shows. The pass draws no
// motion.
Targets through(MarkedTargets drawn) {
    float alpha = drawn.color.a;
    Targets out;
    out.color = float4(drawn.color.rgb * alpha, 1.0 - saturate(alpha));
    out.id = drawn.id;
    return out;
}
