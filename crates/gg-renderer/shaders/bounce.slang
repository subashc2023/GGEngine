// Bounce light's probes as shading reads them: geometry-only indirect irradiance and linear sky
// visibility (`bounce_at`, `bounce_diffuse_specular`), plus the shared atlas layout and update
// structs (`ProbeUpdate`, `ProbesPush`). src/bounce_light.rs places the probes and plans their
// passes; probes.slang and trace.slang's `probes_main` update them.
//
// - Each cascade holds `PROBES` probes spaced by `Probes::corners[c].w`, with toroidal wrapping
//   (`Probes::wraps[c].xyz`) and a stable image slot (`Probes::wraps[c].w` in 0..3).
// - Irradiance tiles are `IRRADIANCE_WAYS` squared (7x7) in `8x8` texels, the upper half of a
//   `768 x 4608` atlas. Texels' centers go from edge to edge of the octahedron, so that each axis is
//   one's (`irradiance_way`). RGB stores sqrt-encoded (`GAMMA = 2.0`) geometry-only irradiance over π;
//   A stores the share of the sky's cosine-weighted light that nothing hides, in [0, 1].
// - Guides are that atlas's lower half, a tile a probe as above it: how much light comes to the probe
//   by each of `GUIDE_SIDE` squared cells of the octahedron, 2 by 2 a texel. The gather's rays go more
//   often where much light comes from (near_rays.slang's `guided_way`).
//
//   A probe's own rays don't: they'd go by what rays of the same even sequence found, and the two
//   depend on each other enough to count light 2% too bright a bounce, 10% in a white room.
// - Distance tiles are `DISTANCES_SIDE` (14x14) inside a 1-texel border (`16x16` tile,
//   `768 x 4608` atlas), pair-packed with even probe moments in RG and odd probe moments in BA: of how
//   near its rays end (`nearness_of`) and of that squared.
// - Shares of the sky are tiles of `SHARES_SIDE` squared (8x8) in a `384 x 2304` atlas of bytes, a tile a
//   pair as the distances': how much of the sky shows to a probe round each way (`share_way`), for the
//   ways up and down in RG of an even probe and BA of an odd one. The irradiance's A blurs that over a
//   hemisphere, where a sky that's only overhead lies in the way of a lobe toward a wall.
// - States (`96 x 288`, the first sixth of a `96 x 1728` atlas) store cell-normalized probe offset in XYZ
//   and state/age in W:
//   `0` entering/uninitialized, `1..1023` the updates an active probe has had (`counted`), `-1` inside
//   geometry (OFF), `-2` open air (OFF). Half more than a count is a probe that the coarsest cascade
//   kept on until now, and a quarter more one that warms anew (`ANEW_SHOWS`). The atlas's next two
//   sixths are `record_texel`'s, then come `turns_texel`'s, and its last two are `wall_texel`'s.

#pragma once

// Irradiance tile and atlas dimensions (`768 x 4608`, guides below).
static const uint IRRADIANCE_WAYS = 7;
static const uint IRRADIANCE_TILE = 8;

// Distance tile and atlas dimensions (`768 x 4608`, pair-packed: even rg, odd ba).
static const uint DISTANCES_SIDE = 14;
static const uint DISTANCES_TILE = DISTANCES_SIDE + 2;

// Texels a side of a tile of the sky's shares.
static const uint SHARES_SIDE = 8;

// Probes per row/column in a cascade slice (`96 x 72 = 6912`; states atlas `96 x 288`).
static const uint PROBE_COLUMNS = 96;
static const uint PAIR_COLUMNS = 48;
static const uint PROBE_ROWS = 72;
static const float2 IRRADIANCE_SIZE =
    float2(PROBE_COLUMNS * IRRADIANCE_TILE, 2u * PROBE_ROWS * PROBE_CASCADES * IRRADIANCE_TILE);
static const float2 DISTANCES_SIZE =
    float2(PAIR_COLUMNS * DISTANCES_TILE, PROBE_ROWS * PROBE_CASCADES * DISTANCES_TILE);

static const float2 SHARES_SIZE =
    float2(PAIR_COLUMNS * SHARES_SIDE, PROBE_ROWS * PROBE_CASCADES * SHARES_SIDE);

static const uint2 RECORD_APART = uint2(0u, PROBE_ROWS * PROBE_CASCADES);

// Ray counts and pair counts per cascade and total.
static const uint RAYS = 64;
static const uint NEE_RAYS = 16;
// Rays a probe aims round the lamps besides (`round_lamp`), all its rays, and a guide's cells across
// and down.
static const uint AIMED_RAYS = 16;
static const uint ALL_RAYS = RAYS + AIMED_RAYS;
static const uint GUIDE_SIDE = 16;
// Where a probe's part of `ProbesPush::nee` holds its aimed rays' ways, after its emitter samples, and
// then the lamps they go round; and how long the part is, in `float4`s.
static const uint AIMED_WAYS = NEE_RAYS * 2u;
static const uint AIMED_LAMPS = AIMED_WAYS + AIMED_RAYS;
static const uint NEE_STRIDE = AIMED_LAMPS + 4u;
static const uint PROBE_PAIRS = PROBES.x * PROBES.y * PROBES.z / 2;
static const uint TOTAL_PROBE_PAIRS = PROBE_PAIRS * PROBE_CASCADES;

// Cell-normalized distance bound: 1.5 * sqrt(3.0).
static const float MOST_NORM = 2.5980762;

// Finite FP32 sentinel for sky misses.
static const float SKY_MISS = 1.0e30;
static const float SKY_MISS_THRESHOLD = 1.0e29;

// In cells:
// - How far off a point probes must see, on its way to the eye. That way is clear for sure, where its
//   normal's may not be: a bevel at a wall's foot leans to the floor, and light under that would show.
// - How far along its normal from there the cell is whose probes it reads; and how much nearer it counts
//   to a probe it faces, against noise in how far that sees.
// - How near a probe stands to a face it was pushed out of.
// - The span over which a cascade fades at its edge.
static const float VIEW_BIAS = 0.12;
static const float NORMAL_BIAS = 0.12;
static const float NEAREST_FACE = 0.05;
static const float EDGE_FADE_CELLS = 1.0;

// Cosine knee for the flat-top front-hemisphere weight: coplanar interior probes (`dot >= WRAP_KNEE`)
// receive full weight so trilinear interpolation does not collapse into probe-grid Mach bands.
static const float WRAP_KNEE = 0.20;
// What a probe behind the surface's plane counts beside those before it, if it sees the point. A bevel at a
// wall's foot faces the floor, and has none before it but under the floor.
static const float BEHIND = 0.01;

// How much a probe that's off a point along `dir_world`, and sees it by `seen` (`seen_weight`), counts at a
// surface of normal `vertex_normal`. One behind its plane that hardly sees it counts by the square of that,
// so that a shade's outside takes little of the light its lamp throws inside.
float front_hemisphere_weight(float3 dir_world, float3 vertex_normal, float seen) {
#if defined(LIGHTS_AIR)
    // Air has no surface: probes all round it count. Only shaders that light air ask, since the
    // least change to one that walks hierarchies can lose KosmicKrisp a value (docs/DEFECTS.md).
    if (all(vertex_normal == float3(0.0))) {
        return seen;
    }
#endif
    return (smoothstep(0.0, WRAP_KNEE, dot(dir_world, vertex_normal)) + BEHIND * seen) * seen;
}

// The updates a probe takes to warm, with priority: 1 finds the lights' own light, 2 to 5 the light
// that bounces on (probes.slang's `STEP`), and the rest average.
static const float WARM_AGE = 10.0;
// Last age left out of view shading: through it, one noisy update decides a probe's light and would
// show as a splotch.
static const float MATURE_FROM = 6.0;

// How much a probe at `age` (`States`' W) counts in view shading while others are warm: next to
// nothing through `MATURE_FROM`, rising linearly to 1 at `WARM_AGE`. A warming cascade hands its
// share down to coarser settled ones. Probes' own rays read all active probes.
//
// It never falls to 0, so that where every probe warms, as once a room's walls have loaded, a point
// takes their light and not a sky's. One that warms anew hands down none (`anew_weight`).
float probe_maturity(float age) {
    float least = age != floor(age) ? 1.0 : 1e-3;
    return max(saturate((age - MATURE_FROM) / (WARM_AGE - MATURE_FROM)), least);
}

// How much of its weight a probe that warms anew ([`ANEW_SHOWS`]) has among those of its cascade, 1 for
// any other. Its first rays are noisy, so beside warm ones, as round a body that walks by, it hardly
// shows until it's warm too. Where all those round a point warm anew, they share its light.
float anew_weight(float age) {
    bool anew = age < WARM_AGE && age != floor(age);
    return anew ? max(saturate((age - MATURE_FROM) / (WARM_AGE - MATURE_FROM)), 0.1) : 1.0;
}

// Square-root storage encoding for irradiance atlas RGB (`sqrt` on store, `x * x` on sample);
// temporal EMA blends in linear space to avoid Jensen energy loss and avoids transcendental `pow`.
float3 encode_irradiance(float3 linear_rgb) {
    return sqrt(max(linear_rgb, 0.0));
}

float3 decode_irradiance(float3 encoded_rgb) {
    float3 s = max(encoded_rgb, 0.0);
    return min(s * s, BRIGHTEST);
}

// `Probes::flags` bit 0: scene has a sky; bit 1: a full reset's probes are warm, hide others that warm.
static const uint PROBE_FLAG_HAS_SKY = 1u;
static const uint PROBE_FLAG_MATURE_ONLY = 2u;
// Bit 2: `Frame::ambient_occlusion` is near_light.slang's image, what's opaque's light from all
// around and in alpha how open it is.
static const uint PROBE_FLAG_NEAR = 4u;

// Packed per-half flags in `ProbesPush::selected[u].y` (low 16 bits = half 0, high 16 = half 1).
static const uint HALF_FLAG_ACTIVE = 1u;
static const uint HALF_FLAG_RESET_AGE = 2u;
// The probe traced its last rays again (`follows`).
static const uint HALF_FLAG_FOLLOWS = 4u;
// And they end elsewhere near it (`near_reach`), so its distances start over.
static const uint HALF_FLAG_SHIFTED = 8u;
static const uint HALF_AGE_SHIFT = 4u;
static const uint HALF_AGE_MASK = 0xFFFu;

// Bits of `ProbeUpdate::relit`, what probes do once the lights or the scene have changed:
// - `RELIT_LOOKS`: active ones look for light that isn't what they hold.
// - `RELIT_WARMS`: those found warm, and settled ones update beside them.
// - `RELIT_FOLLOWS`: settled ones trace their last rays again, and change by as much as what those find.
// - `RELIT_REBUILT`: they look whether what came or went hides or shows something, those turned off too.
// - `RELIT_WAITS`: a look is due once meshes have loaded. Settled ones keep what their last rays found.
// - `RELIT_RENEWS`: settled ones that traced their last rays again in the frame before take new ones.
static const uint RELIT_LOOKS = 1u;
static const uint RELIT_WARMS = 2u;
static const uint RELIT_FOLLOWS = 4u;
static const uint RELIT_REBUILT = 8u;
static const uint RELIT_WAITS = 16u;
static const uint RELIT_RENEWS = 32u;

// Per-frame probe update parameters: `ProbesUpdate` in src/bounce_light.rs (256 bytes).
struct ProbeUpdate {
    // 0..64: delta cells per cascade; w = 1 if full cascade reset, 2 if it was the coarsest until now.
    int4 moved[PROBE_CASCADES];
    // 64..128: xyz = toroidal wrap origin, w = image cascade slot (0..3).
    uint4 wraps[PROBE_CASCADES];
    // 128..192: xyz = cascade corner in frame space, w = spacing (0 = inactive).
    float4 corners[PROBE_CASCADES];
    // 192: the exposure an emission of 1 shows as 1 at, `Frame::emission_exposure`.
    float emission_exposure;
    // 196: 0 from a reset until every probe is known to have entered, so none bounce light unless the
    // frame's `ProbesPush::control` says that none enters, else 1.
    uint bouncing;
    // 200: deterministic RNG seed, 1 more in each frame that updates probes.
    uint seed;
    // 204: max pairs scheduled this frame.
    uint pair_budget;
    // 208: while probes look for new light, how many frames before this one did so.
    uint looked;
    // 212: `history`, of a probe that the view doesn't read.
    uint unseen_history;
    // 216..240: storage and sampled bindless texture slots.
    uint irradiance_storage;
    uint distances_storage;
    uint states_storage;
    uint irradiance_sampled;
    uint distances_sampled;
    uint states_sampled;
    // 240: emitter triangle count for probe NEE.
    uint emitter_count;
    // 244: how many updates a probe that the view reads remembers, at most `MOST_HISTORY`.
    uint history;
    // 248: `RELIT_LOOKS` and `RELIT_WARMS`, by turns after the lights or the scene change, and other such
    // bits, else 0.
    uint relit;
    // 252: of `pair_budget`, the pairs that settled probes may take.
    uint steady_budget;
};

// The view whose depth says which probes it reads: `ProbesView` in src/bounce_light.rs.
struct ProbesView {
    // From the frame's clip space to its world, homogeneous: the depth's own, jitter and all.
    float4x4 world_from_clip;
    // Where the view sees from, in the frame's world.
    float3 eye;
    // The view's depth, a bindless texture, and its size in pixels.
    uint depth;
    uint2 size;
    uint2 unused;
};

// Push constants for probes.slang passes and indirect target of `TracePush::probes` (64 bytes).
struct ProbesPush {
    // 0: per-frame update parameters.
    ProbeUpdate* update;
    // 8: traced probe ray results (`max_pairs * 2 * ALL_RAYS`): those spread evenly, then the aimed.
    float4* rays;
    // 16: each probe's `NEE_STRIDE`: emitter samples (`[2*i]=dir`, `[2*i+1]=flux`), then the ways of
    // its aimed rays, which `ways_main` draws, W 0 for none, and the `Lamps` they go round.
    float4* nee;
    // 24: scheduled pairs (`x = (cascade << 16) | pair_in_cascade`, `y = packed half flags`,
    // `z` = each half's `turn_of`, 16 bits each, `w` = `ProbeUpdate::history` or `unseen_history`
    // (`history_of`), and over its 16 bits one for each half whose shares of the sky start over by its
    // last rays, as `irradiance_main` finds (`SHARES_ANEW_SHIFT`), and one for each whose distances do).
    uint4* selected;
    // 32: `{ selected_pairs, unsettled_pairs, active_pairs, entering_pairs }`, and then
    // `{ seen_pairs, young_pairs, 0, 0 }`: those on that the view reads, and those of them that have had
    // fewer than `REFINED_AGE` updates.
    uint4* control;
    // 40: bitmask of cascades needing `entering_main`.
    uint cascade_mask;
    // 44: the storage slot of the sky's shares, for the passes that write them.
    uint shares;
    // 48: the frame, for `irradiance_main`.
    Frame* frame;
    // 56: the view, for `seen_main`.
    ProbesView* view;
};

// The updates a probe's running mean holds at most (`MOST_HISTORY` in src/bounce_light.rs).
static const uint MOST_HISTORY = 256u;
// The most updates a probe counts: a half float holds no half past it.
static const float MOST_COUNTED = 1023.0;

// What marks the count of a probe that warms anew as its light changes, until it's warm. Its cascade
// keeps its share of the light meanwhile (`anew_weight`), for it holds what a look found there. Were that
// handed down, as by one that scrolls in, a room whose probes all warm would take the light of coarser
// ones outside its walls.
//
// One by which something came or went counts none beside it, because it found light that the probes round
// it still held of what's gone.
static const float ANEW_SHOWS = 0.25;

// What a probe that has had `count` updates counts after the next. Past `MOST_COUNTED` it goes back to
// as many as a mean holds, because `turn_of` needs a count that goes on, and a mean only one that's
// past `ProbeUpdate::history`.
float counted(float count) {
    float next = floor(count) + 1.0;
    if (count < WARM_AGE - 1.0 && count != floor(count)) {
        return next + ANEW_SHOWS;
    }
    return next > MOST_COUNTED ? float(MOST_HISTORY) : next;
}

// Which turn of its rays a probe of state `state` takes next, the same in every pass of an update: as
// many as it has had, or one the frame picks for a probe that's off.
//
// Turns must run on for as long as a probe lives. Any others are no even stretch of `ray_way`'s
// sequence: in a sunlit room where something moves, the light then strays 1.8% over time, not 1.1%.
uint turn_of(ProbeUpdate update, float state) {
    return state >= 0.0 ? uint(state + 0.5) : MOST_HISTORY + update.seed % MOST_HISTORY;
}

// Point `index` of the R2 sequence (Roberts, 2018) from a start of `seed`'s own, by pcg2d (Jarzynski
// and Olano, 2020), each part from 0 to below 1.
float2 r2_point(uint seed, uint index) {
    uint2 at = uint2(seed, seed ^ 0x9E3779B9u) * 1664525u + 1013904223u;
    at.x += at.y * 1664525u;
    at.y += at.x * 1664525u;
    at ^= at >> 16u;
    at.x += at.y * 1664525u;
    at.y += at.x * 1664525u;
    at ^= at >> 16u;
    // The plastic number's inverse and its square, of 2^32.
    at += index * uint2(3242174889u, 2447445414u);
    return float2(at >> 8u) / 16777216.0;
}

// Point `index` of the R3 sequence from a start of `seed`'s own, each part from 0 to below 1. Two
// points of `r2_point`'s at one index would step alike, so a third number from it wouldn't be free of
// the first two.
float3 r3_point(uint seed, uint index) {
    uint3 at = uint3(seed, seed ^ 0x9E3779B9u, seed ^ 0x7F4A7C15u) * 1664525u + 1013904223u;
    at.x += at.y * at.z;
    at.y += at.z * at.x;
    at.z += at.x * at.y;
    at ^= at >> 16u;
    at.x += at.y * at.z;
    at.y += at.z * at.x;
    at.z += at.x * at.y;
    // The inverse of x^4 = x + 1's root, its square and its cube, of 2^32.
    at += index * uint3(3518319155u, 2882110345u, 2360945575u);
    return float3(at >> 8u) / 16777216.0;
}

// Ray `ray` of turn `turn` of the probe in place `probe` of all cascades' images.
//
// A probe's turns run on through one R2 sequence, whose every stretch covers the sphere evenly, and
// so does all of it. So the mean of many updates nears the light faster than the mean of as many
// random rotations. Neighbors' sequences start apart, so their errors differ and cancel.
float3 ray_way(uint probe, uint turn, uint ray) {
    float2 u = r2_point(probe, turn * RAYS + ray);
    float y = 1.0 - 2.0 * u.x;
    float r = sqrt(saturate(1.0 - y * y));
    float phi = 2.0 * PI * u.y;
    return float3(r * cos(phi), y, r * sin(phi));
}

// The updates that a pair's probes remember at most, of its `selected` entry.
uint history_of(uint4 selected) {
    return selected.w & 0xFFFFu;
}

// Where an entry's bits for shares of the sky that start over begin in its W, half 0's first.
static const uint SHARES_ANEW_SHIFT = 16u;
// And those for distances that do, with the shares.
static const uint DISTANCES_ANEW_SHIFT = SHARES_ANEW_SHIFT + 2u;

// The turn of half `half` of a pair, of its `selected` entry.
uint half_turn(uint4 selected, uint half) {
    return half == 0u ? (selected.z & 0xFFFFu) : (selected.z >> 16u);
}

// The place of probe `index` of image `slot` among all cascades' probes.
uint probe_place(uint slot, uint index) {
    return slot * (PROBE_PAIRS * 2u) + index;
}

// The octahedral coordinates of unit direction `w` in [-1, 1]^2 (Y-up octahedron).
float2 octahedral(float3 w) {
    float denom = abs(w.x) + abs(w.y) + abs(w.z);
    float3 n = denom > 0.0 ? w / denom : float3(0.0, 1.0, 0.0);
    float2 p = n.xz;
    if (n.y < 0.0) {
        p = (1.0 - abs(p.yx)) * select(p >= 0.0, float2(1.0), float2(-1.0));
    }
    return p;
}

// The unit direction corresponding to octahedral coordinates `p` in [-1, 1]^2.
float3 from_octahedral(float2 p) {
    float3 n = float3(p.x, 1.0 - abs(p.x) - abs(p.y), p.y);
    if (n.y < 0.0) {
        n.xz = (1.0 - abs(n.zx)) * select(n.xz >= 0.0, float2(1.0), float2(-1.0));
    }
    return normalize(n);
}

// The interior texel of a `side`-wide tile that border texel `texel` mirrors across the
// octahedron's folds, or `texel` itself inside.
uint2 repeated(uint2 texel, uint side) {
    uint last = side + 1u;
    bool left = texel.x == 0u;
    bool right = texel.x == last;
    bool top = texel.y == 0u;
    bool bottom = texel.y == last;
    if ((left || right) && (top || bottom)) {
        return uint2(left ? side : 1u, top ? side : 1u);
    }
    if (top || bottom) {
        return uint2(last - texel.x, top ? 1u : side);
    }
    if (left || right) {
        return uint2(left ? 1u : side, last - texel.y);
    }
    return texel;
}

// The unit direction at the center of interior texel `texel` (in `1..=side`) of a `side`-wide tile.
float3 texel_way(uint2 texel, uint side) {
    float2 p = (float2(texel) - 0.5) / float(side) * 2.0 - 1.0;
    return from_octahedral(p);
}

// The unit direction of texel `texel` of an irradiance tile, each part below `IRRADIANCE_WAYS`.
//
// A floor, a ceiling or a wall along an axis reads one texel, whose hemisphere is its own. Were the
// axes between texels, it would read hemispheres that lean 19 degrees off it, and light would lose or
// gain by that at each bounce.
float3 irradiance_way(uint2 texel) {
    return from_octahedral(float2(texel) / float(IRRADIANCE_WAYS - 1u) * 2.0 - 1.0);
}

// Atlas UV for direction `w` inside irradiance tile `tile`. Texels on both sides of the octahedron's
// folds hold the same ways, so no border repeats them.
float2 irradiance_uv(uint2 tile, float3 w) {
    float2 inside = (octahedral(w) * 0.5 + 0.5) * float(IRRADIANCE_WAYS - 1u) + 0.5;
    return (float2(tile * IRRADIANCE_TILE) + inside) / IRRADIANCE_SIZE;
}

// Probe linear index in a cascade from toroidal 3D slot: across (X), up (Y), deep (Z).
uint probe_index(uint3 slot) {
    return slot.x + PROBES.x * (slot.y + PROBES.y * slot.z);
}

// Probe 3D toroidal slot from its linear index in a cascade.
uint3 probe_slot(uint index) {
    return uint3(index % PROBES.x, (index / PROBES.x) % PROBES.y, index / (PROBES.x * PROBES.y));
}

// Texel in the states atlas (and tile in the irradiance atlas) for probe `index` in image `slot`.
uint2 probe_texel(uint slot, uint index) {
    return uint2(index % PROBE_COLUMNS, index / PROBE_COLUMNS + slot * PROBE_ROWS);
}

// The first of two texels, `RECORD_APART` apart, of what the last rays of probe `index` of image `slot`
// found: the mean of their light over all ways, and in W the rays' turn; and in the second's XYZ, the mean
// of its luminance times its way, and in W the share of the sky's light that nothing hid.
uint2 record_texel(uint slot, uint index) {
    return probe_texel(slot, index) + RECORD_APART;
}

// The texel of pair `pair` of image `slot` that says when the view last read either probe, in X, and
// when they last updated, in Y: as `turns_stamp` of `ProbeUpdate::seed`, or 0 for never. Its Z and W, and
// those of the texel after it, are the first probe's and the second's: the luminance its last updates
// found on average, or 0 since it followed a change, and how far chance takes one of them off that. The
// texel after it holds in X and Y how far the rays of each one's record reach (`near_reach`).
uint2 turns_texel(uint slot, uint pair) {
    return probe_texel(slot, pair * 2u) + RECORD_APART * 3u;
}

// The texel of wall `wall`, 0 or 1, of the two nearest to probe `index` of image `slot`: in XYZ the way to
// it, and in W how far off its plane is, in cells. Where there's no such wall, the way is 0. The two are
// side by side, since they're read together.
uint2 wall_texel(uint slot, uint index, uint wall) {
    return probe_texel(slot, index) * uint2(1u, 2u) + RECORD_APART * 4u + uint2(0u, wall);
}

// A half float holds whole numbers to 2,048.
static const uint TURNS = 2048u;

float turns_stamp(uint seed) {
    return float(seed % TURNS + 1u);
}

// How many frames before that of `seed` one of stamp `stamp` was, modulo `TURNS`, or the most for never.
uint turns_since(uint seed, float stamp) {
    return stamp >= 1.0 ? (seed % TURNS + 1u + TURNS - uint(stamp)) % TURNS : TURNS - 1u;
}

// The first texel of probe `index`'s guide, in image `slot`.
uint2 guide_origin(uint slot, uint index) {
    return (probe_texel(slot, index) + uint2(0u, PROBE_ROWS * PROBE_CASCADES)) * IRRADIANCE_TILE;
}

// The guide's cell that unit way `way` is in.
uint2 guide_cell(float3 way) {
    return min(uint2((octahedral(way) * 0.5 + 0.5) * float(GUIDE_SIDE)), GUIDE_SIDE - 1u);
}

// The density by solid angle of unit way `way`, drawn evenly from its cell of the octahedron, which
// was picked by chance `share`.
float guide_density(float3 way, float share) {
    // A cell's side is 2 / `GUIDE_SIDE`, and the octahedron's face there is `1 / l` away.
    float l = abs(way.x) + abs(way.y) + abs(way.z);
    return share * (float(GUIDE_SIDE * GUIDE_SIDE) * 0.25) / (l * l * l);
}

// Tile in the distances atlas for the pair containing probe `index` in image `slot`.
uint2 pair_tile(uint slot, uint index) {
    uint pair = index / 2u;
    return uint2(pair % PAIR_COLUMNS, pair / PAIR_COLUMNS + slot * PROBE_ROWS);
}

// Atlas UV for direction `w` inside `tile` of an atlas of `size` texels and `side` interior side.
float2 tile_uv(uint2 tile, uint side, float3 w, float2 size) {
    float2 inside = (octahedral(w) * 0.5 + 0.5) * float(side) + 1.0;
    return (float2(tile * (side + 2u)) + inside) / size;
}

// The way up of texel `texel` of a tile of the sky's shares. Its way down is the same with Y turned over.
//
// Half the octahedron is a square turned by 45 degrees. Texels' centers go from edge to edge of it, so
// ways along the horizon are in both halves, and no look-up reads past its tile.
float3 share_way(uint2 texel) {
    float2 p = float2(texel) / float(SHARES_SIDE - 1u) * 2.0 - 1.0;
    float2 level = 0.5 * float2(p.x + p.y, p.x - p.y);
    return normalize(float3(level.x, 1.0 - abs(level.x) - abs(level.y), level.y));
}

// How much of the sky shows to probe `index` of image `slot` round unit way `way`, by the image of the
// shares, `shares`.
float sky_share(Texture2D shares, uint slot, uint index, float3 way) {
    float2 level = way.xz / (abs(way.x) + abs(way.y) + abs(way.z));
    float2 p = float2(level.x + level.y, level.x - level.y);
    float2 inside = (p * 0.5 + 0.5) * float(SHARES_SIDE - 1u) + 0.5;
    float2 uv = (float2(pair_tile(slot, index) * SHARES_SIDE) + inside) / SHARES_SIZE;
    float4 pair = shares.SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0);
    float2 halves = (index & 1u) != 0u ? pair.ba : pair.rg;
    return way.y < 0.0 ? halves.g : halves.r;
}

// The way that leans off `normal` by an angle of sine `sine` and cosine `cosine`, turned by `phi`.
float3 turned_from(float3 normal, float sine, float cosine, float phi) {
    // A basis round the normal (Duff et al., "Building an Orthonormal Basis, Revisited", 2017).
    float s = normal.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + normal.z);
    float b = normal.x * normal.y * a;
    float3 across = float3(1.0 + s * normal.x * normal.x * a, s * b, -s * normal.x);
    float3 along = float3(b, s + normal.y * normal.y * a, -normal.y);
    return normalize(sine * cos(phi) * across + sine * sin(phi) * along + cosine * normal);
}

// Lamps' surroundings, where rays are aimed: a shade's inside or the wall by a sconce is small and far
// brighter than all else in a room, so rays spread evenly find it by luck, which shows as patches.

// How far round a lamp what it lights is far brighter than all else, past the radius of a shade; and
// how near it a way counts no more for being nearer.
static const float LAMP_ROUND = 0.35;
static const float LAMP_NEAREST = 0.02;
// The lamps a point's or a probe's rays go round, of those it gets the most light from.
static const uint LAMPS_ROUND = 4u;

// Those lamps: where each is from the point, and how much light comes from it, of all theirs.
struct Lamps {
    float3 between[LAMPS_ROUND];
    float share[LAMPS_ROUND];
};

Lamps lamps_round(Frame* frame, float3 world) {
    Lamps lamps;
    for (uint i = 0u; i < LAMPS_ROUND; i++) {
        lamps.between[i] = float3(0.0);
        lamps.share[i] = 0.0;
    }
    Light* lights = frame->lights;
    uint count = min(frame->light_count, 256u);
    for (uint i = 0u; i < count; i++) {
        Light lamp = lights[i];
        float3 between = lamp.position - world;
        float far2 = dot(between, between);
        if (lamp.kind == 0u || far2 <= LAMP_ROUND * LAMP_ROUND
            || far2 * lamp.inverse_range * lamp.inverse_range >= 1.0) {
            continue;
        }
        float light = luminance(lamp.color) / far2;
        uint least = 0u;
        for (uint k = 1u; k < LAMPS_ROUND; k++) {
            least = lamps.share[k] < lamps.share[least] ? k : least;
        }
        if (light > lamps.share[least]) {
            lamps.share[least] = light;
            lamps.between[least] = between;
        }
    }
    float total = 0.0;
    for (uint k = 0u; k < LAMPS_ROUND; k++) {
        total += lamps.share[k];
    }
    for (uint k = 0u; k < LAMPS_ROUND; k++) {
        lamps.share[k] /= max(total, 1.0e-20);
    }
    return lamps;
}

// How far off the lamp at `between` a ray along `way` passes, squared, or past all where it goes the
// other way.
float passes2(float3 between, float3 way) {
    float along = dot(between, way);
    return along > 0.0 ? max(dot(between, between) - along * along, 0.0) : 1.0e9;
}

// How much brighter than its mean over the cone round a lamp `way` is likely to be, as what stands
// `d` off a lamp takes light by 1 / d^2; and in `density`, the solid angle's by which `round_lamp`
// draws it.
//
// Both go by `1 / (d^2 + LAMP_NEAREST^2)` over the disk of `LAMP_ROUND` across the way to the lamp.
float lamp_peak(Lamps lamps, float3 way, out float density) {
    const float nearest2 = LAMP_NEAREST * LAMP_NEAREST;
    const float round2 = LAMP_ROUND * LAMP_ROUND;
    const float whole = log(1.0 + round2 / nearest2);
    float peak = 0.0;
    density = 0.0;
    for (uint k = 0u; k < LAMPS_ROUND; k++) {
        if (!(lamps.share[k] > 0.0)) {
            continue;
        }
        float3 between = lamps.between[k];
        float off2 = passes2(between, way);
        if (off2 < round2) {
            float over = 1.0 / (off2 + nearest2);
            peak = max(peak, round2 * over / whole);
            // On the disk `off2` is at the way's nearest to the lamp, a sine of the angle off it.
            float far2 = dot(between, between);
            density += lamps.share[k] * over / (PI * whole) * far2 * sqrt(max(1.0 - off2 / far2, 0.0));
        }
    }
    return peak;
}

// A way that passes a lamp within `LAMP_ROUND`, by `u`: false where there's no lamp.
bool round_lamp(Lamps lamps, float3 u, out float3 way) {
    way = float3(0.0, 1.0, 0.0);
    float left = u.z;
    uint picked = LAMPS_ROUND;
    for (uint k = 0u; k < LAMPS_ROUND; k++) {
        if (lamps.share[k] > 0.0) {
            picked = k;
            left -= lamps.share[k];
            if (left < 0.0) {
                break;
            }
        }
    }
    if (picked == LAMPS_ROUND) {
        return false;
    }
    float3 between = lamps.between[picked];
    const float nearest2 = LAMP_NEAREST * LAMP_NEAREST;
    const float whole = log(1.0 + LAMP_ROUND * LAMP_ROUND / nearest2);
    float off2 = nearest2 * (exp(u.x * whole) - 1.0);
    float sine2 = min(off2 / dot(between, between), 1.0);
    way = turned_from(normalize(between), sqrt(sine2), sqrt(1.0 - sine2), TAU * u.y);
    return true;
}

// Geometric and shading inputs for sampling bounce light at a surface point.
struct Ways {
    float3 world;
    // Geometric/interpolated normal: drives NORMAL_BIAS and `front_hemisphere_weight`. 0 in air, in
    // shaders that define LIGHTS_AIR.
    float3 vertex_normal;
    // Shaded normal (or reflection direction): drives octahedral irradiance lookup only.
    float3 normal;
    // Unit vector toward eye or ray origin: drives VIEW_BIAS.
    float3 view;
};

// A lobe that takes a probe's light and share of the sky, about a way: how much of its share is a cosine's
// over the hemisphere, `wide`, and the rest that round the way alone; and one over how much of each lies
// above the surface's horizon, below which the surface hides the sky and reflects none of it.
struct LobeShare {
    float wide;
    // Of what lies round the way, and of the cosine's.
    float above;
    float above_wide;
};

// The roughness from which a lobe's share of the sky starts to be a cosine's, and that at which it would
// be. In a model of Sponza's courts, whose sky is overhead, these come nearest rays along GGX's lobes.
static const float WIDE_FROM = 0.5;
static const float WIDE_WHOLE = 1.1;
// About how far a look-up in the sky's shares reaches round its way, as a Gaussian's deviation in radians:
// a texel's lobe (`SHARE_POWER` in probes.slang) and the way between texels, which is longest by the
// horizon. So a level floor under an open sky takes at least 97% of it, seen at any glance.
static const float SHARE_REACH = 0.3;

// A cosine's lobe, for look-ups that take no other.
static const LobeShare COSINE = { 1.0, 1.0, 1.0 };

// The lobe of GGX of `roughness` about unit way `way`, off a surface of normal `normal` or through it, as
// glass passes light: the surface cuts either alike.
LobeShare lobe_share(float3 normal, float3 way, float roughness) {
    float sine = abs(dot(normal, way));
    LobeShare lobe;
    lobe.wide = smoothstep(WIDE_FROM, WIDE_WHOLE, roughness);
    // A Gaussian's share past a plane, by the logistic curve.
    lobe.above = 1.0 + exp(-1.7 / SHARE_REACH * sine);
    lobe.above_wide = 2.0 / (1.0 + sine);
    return lobe;
}

// What `lobe` about `way` takes of `held`, probe `index`'s light and share of the sky over a cosine's lobe
// there: in A its own share of the sky, and in RGB the light, less what it takes the sky's for.
float4 over_lobe(Frame* frame, uint slot, uint index, float3 way, LobeShare lobe, float4 held) {
    float narrow = sky_share(textures[frame.sky_shares], slot, index, way) * lobe.above;
    float share = lerp(saturate(narrow), saturate(held.a * lobe.above_wide), lobe.wide);
    return float4(held.rgb * saturate((1.0 - share) / max(1.0 - held.a, 1e-4)), share);
}

// How near what's `cells` off a probe is, from 16 at the probe to next to 0 past two cells: what its
// distances' moments are of.
//
// Past a roof's or a window's edge, a few of a texel's rays go far where most end near. In distances those
// few widen the spread so much that by Chebyshev's bound a probe on a sunlit roof lit the room under it.
// Here all that's far is next to 0, so they widen it little (exponential variance shadow maps do so:
// Lauritzen and McCool, "Layered Variance Shadow Maps", 2008). The 16 keeps squares of what's far within
// half floats.
float nearness_of(float cells) {
    return 16.0 * exp(-3.0 * cells);
}

// How far off what's as near as `nearness` is, in cells: `nearness_of` undone.
float cells_of(float nearness) {
    return log(16.0 / max(nearness, 1e-6)) / 3.0;
}

// How much a probe that sees `moments`, of how near its rays end and its square, toward a point counts
// there, `dist` cells off: 1 where the point is no farther than they reach, and past it the cube of
// Chebyshev's bound on the share that reach it. The floor keeps the order of probes that all are
// hidden, as in a crevice.
float seen_weight(float dist, float2 moments) {
    float nearness = nearness_of(dist);
    if (nearness >= moments.x) {
        return 1.0;
    }
    float variance = max(moments.y - moments.x * moments.x, 0.0);
    float past = moments.x - nearness;
    float seen = variance / max(variance + past * past, 1e-12);
    return max(seen * seen * seen, 1e-6 * seen);
}

// What a probe counts at a point past one of its walls ([`past_walls`]), in cells:
// - How far past a wall's plane a point is before that wall hides it, and over how much more it comes to.
// - Over what distance past it that goes again: from there a probe's distances tell well enough.
// - What's added to the first for a surface that lies along the wall and faces the probe, by the square of
//   how much it does: a floor that isn't quite flat goes past the plane of the part near a probe.
// - What's taken off for one that faces away: the wall's other side, or as good as it. Else a probe over a
//   ceiling lamp, bright by its light, showed through beside it.
static const float PAST_WALL = 0.001;
static const float PAST_WALL_FADE = 0.003;
static const float2 PAST_FAR = float2(0.2, 0.4);
static const float PAST_ALONG = 0.15;
static const float PAST_SIDE = 0.05;
// Whether the wall reaches that point is told by how far the probe's rays go toward one over its surface:
// - How far over it, at least, and as a share of how far over it the probe is.
// - From what times as far as that one is the wall starts not to be there, and where it isn't. Where the
//   point shows, the rays go on to its surface, by 1 / (1 - the share).
static const float OVER_LEAST = 0.3;
static const float OVER_SHARE = 0.4;
static const float2 OPEN = float2(1.2, 1.5);
// The least weight of a probe whose walls are asked for. What's less shows only if it's far brighter.
static const float PAST_ASKED = 1e-4;
// What's left of a hidden probe, so that where walls hide them all, their order holds. How much of the
// point's light its cascade gives goes by the weights without walls: there it still tells it best.
static const float PAST_LEAVES = 1e-3;

// How much of probe `index` of image `slot` reaches a point `off` it, in cells, on a surface of normal
// `normal`, past the probe's walls: 1, or next to nothing where one stands between them.
//
// A probe's distances are too blurred to tell a point from a wall that's a tenth of a cell before it. So
// one outside a room whose walls are thin saw into it along every edge, and drew a ragged dark or bright
// line there. A plane tells to a hundredth of that. But a wall ends: a box's top lies past the plane of
// its side, and a probe over the top sees it. There the way to just over the point's surface is open, and
// in a room's corner the wall goes on across it.
//
// Only what shades the view's surfaces defines `ASKS_WALLS`. Asked by the kernels that walk hierarchies,
// KosmicKrisp lost values in reflections in 1 frame of 500 (docs/DEFECTS.md). Occlusion takes the light near
// a point over that all round it, which leave out the same probes either way.
#if defined(ASKS_WALLS)
float past_walls(Texture2D states, Texture2D distances, uint slot, uint index, float3 off,
                 float3 normal, float weight) {
    if (weight < PAST_ASKED) {
        return 1.0;
    }
#if defined(LIGHTS_AIR)
    // Air has no surface to look over, and no joints: glass asks for what's behind it.
    if (all(normal == float3(0.0))) {
        return 1.0;
    }
#endif
    float hidden = 0.0;
    for (uint i = 0u; i < 2u; i++) {
        float4 wall = states.Load(int3(wall_texel(slot, index, i), 0));
        float along = dot(wall.xyz, normal);
        float spare = along < 0.0 ? PAST_ALONG * along * along : -PAST_SIDE * smoothstep(0.9, 1.0, along);
        float past = dot(wall.xyz, off) - wall.w;
        float hides = saturate((past - PAST_WALL - spare) / PAST_WALL_FADE)
            * (1.0 - smoothstep(PAST_FAR.x, PAST_FAR.y, past));
        hidden = max(hidden, hides);
    }
    if (!(hidden > 0.0)) {
        return 1.0;
    }
    float3 over = off + normal * max(OVER_LEAST, -OVER_SHARE * dot(off, normal));
    float far = length(over);
    float4 both = distances.SampleLevel(
        samplers[LINEAR_CLAMP],
        tile_uv(pair_tile(slot, index), DISTANCES_SIDE, over / max(far, 1e-6), DISTANCES_SIZE), 0.0);
    float reaches = cells_of((index & 1u) != 0u ? both.b : both.r);
    hidden *= 1.0 - smoothstep(OPEN.x * far, OPEN.y * far, reaches);
    return 1.0 - hidden * (1.0 - PAST_LEAVES);
}
#endif

// Evaluates one cascade at `ways` for a single lookup direction (`ways.normal`), returning
// `float4(geom_irradiance, sky_vis)` and smooth `blend`. When `mature_only` is true, warming probes
// (`age <= MATURE_FROM`) hand their weight down to coarser cascades instead of showing 1-pass noise.
// Where `LOBES`, `lobe` about that direction takes it (`over_lobe`), else a cosine's.
bool cascade_bounce_single<let LOBES : bool>(Frame* frame, uint cascade, Ways ways, LobeShare lobe,
                                             bool mature_only, out float4 value,
                                             out float blend) {
    value = float4(0.0);
    blend = 0.0;
    float4 corner = frame.probes.corners[cascade];
    float spacing = corner.w;
    if (!(spacing > 0.0)) {
        return false;
    }
    float3 biased = ways.world + ways.view * (VIEW_BIAS * spacing);
    float3 local = (biased - corner.xyz) / spacing + ways.vertex_normal * NORMAL_BIAS;
    float3 base = floor(local);
    if (!(all(base >= 0.0) && all(base <= float3(PROBES) - 2.0))) {
        return false;
    }
    float3 from_edges = min(local, float3(PROBES) - 1.0 - local);
    float edge_fade =
        smoothstep(0.0, EDGE_FADE_CELLS, min(min(from_edges.x, from_edges.y), from_edges.z));
    if (!(edge_fade > 0.0)) {
        return false;
    }
    float3 alpha = local - base;
    uint3 wraps = frame.probes.wraps[cascade].xyz;
    uint slot = frame.probes.wraps[cascade].w;
    Texture2D irradiance = textures[frame.probes.irradiance];
    Texture2D distances = textures[frame.probes.distances];
    Texture2D states = textures[frame.probes.states];
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 geom_sum = float3(0.0);
    float sky_sum = 0.0;
    // The probes' weights, and before their walls hide them.
    float weight_sum = 0.0;
#if defined(ASKS_WALLS)
    float reached_sum = 0.0;
#endif
    float mature_sum = 0.0;
    // One that starts over since something came or went by it sends other probes no light until its next
    // update ([`ANEW_SHOWS`]).
    float least = mature_only ? 0.0 : 0.5;
    for (uint i = 0u; i < 8u; i++) {
        uint3 step = uint3(i & 1u, (i >> 1u) & 1u, i >> 2u);
        uint3 p = uint3(base) + step;
        uint index = probe_index((wraps + p) % PROBES);
        float4 state = states.Load(int3(probe_texel(slot, index), 0));
        if (!(state.w > least)) {
            continue;
        }
        float3 probe = corner.xyz + (float3(p) + state.xyz) * spacing;
        float3 to_probe = probe - biased;
        float dist = length(to_probe);
        float3 toward = dist > 1e-6 ? to_probe / dist : ways.vertex_normal;
        float3 from_world = probe - ways.world;
        float len2 = dot(from_world, from_world);
        float3 dir_world = len2 > 1e-12 ? from_world * rsqrt(len2) : ways.vertex_normal;
        float d_norm =
            max(dist / spacing - NORMAL_BIAS * max(dot(toward, ways.vertex_normal), 0.0), 0.0);
        float4 both = distances.SampleLevel(
            clamp_, tile_uv(pair_tile(slot, index), DISTANCES_SIDE, -toward, DISTANCES_SIZE), 0.0);
        float2 moments = (index & 1u) != 0u ? both.ba : both.rg;
        float weight = front_hemisphere_weight(dir_world, ways.vertex_normal,
                                               seen_weight(d_norm, moments));
        float3 trilinear = select(step != 0u, alpha, 1.0 - alpha);
        weight *= trilinear.x * trilinear.y * trilinear.z;
        weight *= mature_only ? anew_weight(state.w) : 1.0;
        if (!(weight > 0.0)) {
            continue;
        }
#if defined(ASKS_WALLS)
        reached_sum += weight;
        weight *= past_walls(states, distances, slot, index, -from_world / spacing, ways.vertex_normal,
                             weight);
#endif
        weight_sum += weight;
        float mature = mature_only ? (weight * probe_maturity(state.w)) : weight;
        if (!(mature > 0.0)) {
            continue;
        }
        uint2 tile = probe_texel(slot, index);
        float4 sample = irradiance.SampleLevel(clamp_, irradiance_uv(tile, ways.normal), 0.0);
        // Decode sqrt-encoded irradiance per probe before weighted sum; alpha stays linear sky_vis.
        float3 geom = decode_irradiance(sample.rgb);
        if (LOBES) {
            float4 taken = over_lobe(frame, slot, index, ways.normal, lobe,
                                     float4(geom, saturate(sample.a)));
            geom_sum += mature * taken.rgb;
            sky_sum += mature * taken.a;
        } else {
            geom_sum += mature * geom;
            sky_sum += mature * saturate(sample.a);
        }
        mature_sum += mature;
    }
    if (!(mature_sum > 0.0)) {
        return false;
    }
    // Only blend down to coarser cascades when almost all 8 probes are occluded/off; near walls or
    // corners 1-4 valid interior probes have small `weight_sum` (~0.01-0.08) and must NOT be diluted
    // by coarser cascades that straddle the wall. Warming probes hand their share down too.
#if defined(ASKS_WALLS)
    float coverage = saturate(reached_sum / 0.002);
#else
    float coverage = saturate(weight_sum / 0.002);
#endif
    blend = coverage * edge_fade * saturate(mature_sum / weight_sum);
    if (!(blend > 0.0)) {
        return false;
    }
    value = float4(geom_sum, sky_sum) / mature_sum;
    return true;
}

// Evaluates one cascade at `ways` for both diffuse (`ways.normal`) and specular (`reflect_dir`),
// sharing the geometric Chebyshev and backface weights across both octahedral lookups. Where `LOBES`,
// `lobe` takes the specular (`over_lobe`), else a cosine's. Where `ONE`, one probe stands for all, picked
// by `chance`, a random number from 0 to below 1, as often as it weighs, for 2 reads of their light and one
// of their shares of the sky in place of 16 and 8. What's left of `chance` is uniform still.
bool cascade_bounce_pair<let LOBES : bool, let ONE : bool>(
    Frame* frame, uint cascade, Ways ways, float3 reflect_dir, LobeShare lobe, bool mature_only,
    inout float chance, out float4 diff_value, out float4 spec_value, out float blend) {
    diff_value = float4(0.0);
    spec_value = float4(0.0);
    blend = 0.0;
    float4 corner = frame.probes.corners[cascade];
    float spacing = corner.w;
    if (!(spacing > 0.0)) {
        return false;
    }
    float3 biased = ways.world + ways.view * (VIEW_BIAS * spacing);
    float3 local = (biased - corner.xyz) / spacing + ways.vertex_normal * NORMAL_BIAS;
    float3 base = floor(local);
    if (!(all(base >= 0.0) && all(base <= float3(PROBES) - 2.0))) {
        return false;
    }
    float3 from_edges = min(local, float3(PROBES) - 1.0 - local);
    float edge_fade =
        smoothstep(0.0, EDGE_FADE_CELLS, min(min(from_edges.x, from_edges.y), from_edges.z));
    if (!(edge_fade > 0.0)) {
        return false;
    }
    float3 alpha = local - base;
    uint3 wraps = frame.probes.wraps[cascade].xyz;
    uint slot = frame.probes.wraps[cascade].w;
    Texture2D irradiance = textures[frame.probes.irradiance];
    Texture2D distances = textures[frame.probes.distances];
    Texture2D states = textures[frame.probes.states];
    SamplerState clamp_ = samplers[LINEAR_CLAMP];
    float3 diff_geom_sum = float3(0.0);
    float diff_sky_sum = 0.0;
    float3 spec_geom_sum = float3(0.0);
    float spec_sky_sum = 0.0;
    // The probes' weights, and before their walls hide them.
    float weight_sum = 0.0;
#if defined(ASKS_WALLS)
    float reached_sum = 0.0;
#endif
    float mature_sum = 0.0;
    uint picked = 0u;
    // One that starts over since something came or went by it sends other probes no light until its next
    // update ([`ANEW_SHOWS`]).
    float least = mature_only ? 0.0 : 0.5;
    for (uint i = 0u; i < 8u; i++) {
        uint3 step = uint3(i & 1u, (i >> 1u) & 1u, i >> 2u);
        uint3 p = uint3(base) + step;
        uint index = probe_index((wraps + p) % PROBES);
        float4 state = states.Load(int3(probe_texel(slot, index), 0));
        if (!(state.w > least)) {
            continue;
        }
        float3 probe = corner.xyz + (float3(p) + state.xyz) * spacing;
        float3 to_probe = probe - biased;
        float dist = length(to_probe);
        float3 toward = dist > 1e-6 ? to_probe / dist : ways.vertex_normal;
        float3 from_world = probe - ways.world;
        float len2 = dot(from_world, from_world);
        float3 dir_world = len2 > 1e-12 ? from_world * rsqrt(len2) : ways.vertex_normal;
        float d_norm =
            max(dist / spacing - NORMAL_BIAS * max(dot(toward, ways.vertex_normal), 0.0), 0.0);
        float4 both = distances.SampleLevel(
            clamp_, tile_uv(pair_tile(slot, index), DISTANCES_SIDE, -toward, DISTANCES_SIZE), 0.0);
        float2 moments = (index & 1u) != 0u ? both.ba : both.rg;
        float weight = front_hemisphere_weight(dir_world, ways.vertex_normal,
                                               seen_weight(d_norm, moments));
        float3 trilinear = select(step != 0u, alpha, 1.0 - alpha);
        weight *= trilinear.x * trilinear.y * trilinear.z;
        weight *= mature_only ? anew_weight(state.w) : 1.0;
        if (!(weight > 0.0)) {
            continue;
        }
#if defined(ASKS_WALLS)
        reached_sum += weight;
        weight *= past_walls(states, distances, slot, index, -from_world / spacing, ways.vertex_normal,
                             weight);
#endif
        weight_sum += weight;
        float mature = mature_only ? (weight * probe_maturity(state.w)) : weight;
        if (!(mature > 0.0)) {
            continue;
        }
        if (ONE) {
            mature_sum += mature;
            float share = mature / mature_sum;
            bool takes = chance < share;
            chance = takes ? chance / share : (chance - share) / (1.0 - share);
            picked = takes ? index : picked;
            continue;
        }
        uint2 tile = probe_texel(slot, index);
        float4 diff_sample = irradiance.SampleLevel(clamp_, irradiance_uv(tile, ways.normal), 0.0);
        float4 spec_sample = irradiance.SampleLevel(clamp_, irradiance_uv(tile, reflect_dir), 0.0);
        diff_geom_sum += mature * decode_irradiance(diff_sample.rgb);
        diff_sky_sum += mature * saturate(diff_sample.a);
        if (LOBES) {
            float4 held = float4(decode_irradiance(spec_sample.rgb), saturate(spec_sample.a));
            float4 taken = over_lobe(frame, slot, index, reflect_dir, lobe, held);
            spec_geom_sum += mature * taken.rgb;
            spec_sky_sum += mature * taken.a;
        } else {
            spec_geom_sum += mature * decode_irradiance(spec_sample.rgb);
            spec_sky_sum += mature * saturate(spec_sample.a);
        }
        mature_sum += mature;
    }
    if (!(mature_sum > 0.0)) {
        return false;
    }
#if defined(ASKS_WALLS)
    float coverage = saturate(reached_sum / 0.002);
#else
    float coverage = saturate(weight_sum / 0.002);
#endif
    blend = coverage * edge_fade * saturate(mature_sum / weight_sum);
    if (!(blend > 0.0)) {
        return false;
    }
    if (ONE) {
        uint2 tile = probe_texel(slot, picked);
        diff_value = irradiance.SampleLevel(clamp_, irradiance_uv(tile, ways.normal), 0.0);
        spec_value = irradiance.SampleLevel(clamp_, irradiance_uv(tile, reflect_dir), 0.0);
        diff_value = float4(decode_irradiance(diff_value.rgb), saturate(diff_value.a));
        spec_value = float4(decode_irradiance(spec_value.rgb), saturate(spec_value.a));
        if (LOBES) {
            spec_value = over_lobe(frame, slot, picked, reflect_dir, lobe, spec_value);
        }
        return true;
    }
    float inv = 1.0 / mature_sum;
    diff_value = float4(diff_geom_sum, diff_sky_sum) * inv;
    spec_value = float4(spec_geom_sum, spec_sky_sum) * inv;
    return true;
}

// How far inside the coarsest cascade a point is, from 0 at its edge to 1 a cell in. Past it no
// probe says what the point sees, and it takes the whole sky. Inside, a point that no probe sees
// takes the light of those nearest to seeing it, not a sky that nothing there shows.
float volume_share(Frame* frame, Ways ways) {
    float4 corner = frame.probes.corners[PROBE_CASCADES - 1u];
    if (!(corner.w > 0.0)) {
        return 1.0;
    }
    float3 local = (ways.world - corner.xyz) / corner.w;
    float3 from_edges = min(local, float3(PROBES) - 1.0 - local);
    return smoothstep(0.0, EDGE_FADE_CELLS, min(min(from_edges.x, from_edges.y), from_edges.z));
}

// Samples bounce light across all active cascades for `ways`, returning
// `float4(geom_irradiance, sky_vis)` blended from finest to coarsest and fading to `(0, 0, 0, 1)`.
float4 bounce_taken<let LOBES : bool>(Frame* frame, Ways ways, LobeShare lobe, bool mature_only) {
    if (frame.probes.irradiance == 0u) {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    float4 result = float4(0.0);
    float remaining = 1.0;
    [ForceUnroll]
    for (uint c = 0u; c < PROBE_CASCADES; c++) {
        float4 cascade_val;
        float blend;
        if (cascade_bounce_single<LOBES>(frame, c, ways, lobe, mature_only, cascade_val, blend)) {
            float w = remaining * blend;
            result += w * cascade_val;
            remaining -= w;
            if (remaining <= 1e-4) {
                break;
            }
        }
    }
    float held = 1.0 - remaining;
    float inside = held > 0.0 ? volume_share(frame, ways) : 0.0;
    return result * (inside / max(held, 1e-6)) + float4(0.0, 0.0, 0.0, 1.0 - inside);
}

// Bounce light over a cosine's lobe about `ways.normal`.
float4 bounce_at_with(Frame* frame, Ways ways, bool mature_only) {
    return bounce_taken<false>(frame, ways, COSINE, mature_only);
}

// Samples bounce light for view shading (glass and ray-traced reflections), fading newly scrolled
// probes in only once they're warm (`probe_maturity`), after the first settling.
float4 bounce_at(Frame* frame, Ways ways) {
    bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
    return bounce_at_with(frame, ways, mature_only);
}

// `bounce_at` over GGX's lobe of `roughness` about `ways.normal`, for passes whose frame has the sky's
// shares.
float4 bounce_along(Frame* frame, Ways ways, float roughness) {
    bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
    LobeShare lobe = lobe_share(ways.vertex_normal, ways.normal, roughness);
    return bounce_taken<true>(frame, ways, lobe, mature_only);
}

// How `bounce_both_with` goes over the cascades. What shades the view's models, and its occlusion, define
// `SHADES_VIEW` and take the look-up in a loop: four copies of it made Bistro's shading 2% slower on an M5
// Max. The rest unrolls it, as kernels that walk hierarchies must. With a loop here and one for all the
// lights a ray's hit shades by, KosmicKrisp lost values (docs/DEFECTS.md) in 1 to 5% of the frames of
// probes, the gather and reflections.
#if defined(SHADES_VIEW)
#define OVER_CASCADES [loop]
#else
#define OVER_CASCADES [ForceUnroll]
#endif

// Samples bounce light across all active cascades for both diffuse (`ways.normal`) and specular
// (`reflect_dir`), sharing geometric weights and smooth cascade blending. Where `ONE`, by one probe a
// cascade, picked by `chance`.
void bounce_both_with<let LOBES : bool, let ONE : bool>(
    Frame* frame, Ways ways, float3 reflect_dir, LobeShare lobe, bool mature_only, float chance,
    out float4 diffuse_bounce, out float4 specular_bounce) {
    if (frame.probes.irradiance == 0u) {
        diffuse_bounce = float4(0.0, 0.0, 0.0, 1.0);
        specular_bounce = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    float4 diff_res = float4(0.0);
    float4 spec_res = float4(0.0);
    float remaining = 1.0;
    OVER_CASCADES
    for (uint c = 0u; c < PROBE_CASCADES; c++) {
        float4 diff_val;
        float4 spec_val;
        float blend;
        if (cascade_bounce_pair<LOBES, ONE>(frame, c, ways, reflect_dir, lobe, mature_only, chance,
                                            diff_val, spec_val, blend)) {
            float w = remaining * blend;
            diff_res += w * diff_val;
            spec_res += w * spec_val;
            remaining -= w;
            if (remaining <= 1e-4) {
                break;
            }
        }
    }
    float held = 1.0 - remaining;
    float inside = held > 0.0 ? volume_share(frame, ways) : 0.0;
    float scale = inside / max(held, 1e-6);
    float4 fallback = float4(0.0, 0.0, 0.0, 1.0 - inside);
    diffuse_bounce = diff_res * scale + fallback;
    specular_bounce = spec_res * scale + fallback;
}

// `bounce_both_with` for view shading, as `bounce_at`.
void bounce_diffuse_specular(Frame* frame, Ways ways, float3 reflect_dir,
                             out float4 diffuse_bounce, out float4 specular_bounce) {
    bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
    bounce_both_with<false, false>(frame, ways, reflect_dir, COSINE, mature_only, 0.0,
                                   diffuse_bounce, specular_bounce);
}

// `bounce_diffuse_along` by one probe a cascade, picked by `chance`: its mean over many rays, each of which
// takes a chance of its own, is that light.
void bounce_by_one(Frame* frame, Ways ways, float3 reflect_dir, float roughness, float chance,
                   out float4 diffuse_bounce, out float4 specular_bounce) {
    bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
    LobeShare lobe = lobe_share(ways.vertex_normal, reflect_dir, roughness);
    bounce_both_with<true, true>(frame, ways, reflect_dir, lobe, mature_only, chance, diffuse_bounce,
                                 specular_bounce);
}

// `bounce_diffuse_specular`, its specular over GGX's lobe of `roughness`, as `bounce_along`.
void bounce_diffuse_along(Frame* frame, Ways ways, float3 reflect_dir, float roughness,
                          out float4 diffuse_bounce, out float4 specular_bounce) {
    bool mature_only = (frame.probes.flags & PROBE_FLAG_MATURE_ONLY) != 0u;
    LobeShare lobe = lobe_share(ways.vertex_normal, reflect_dir, roughness);
    bounce_both_with<true, false>(frame, ways, reflect_dir, lobe, mature_only, 0.0, diffuse_bounce,
                                  specular_bounce);
}

// `bounce_both_with` for what a probe's ray finds. It reads all active probes (`age >= 1`), so that
// light bounces on while they warm.
void bounce_for_probe(Frame* frame, Ways ways, float3 toward, out float4 diffuse_bounce,
                      out float4 specular_bounce) {
    bounce_both_with<false, false>(frame, ways, toward, COSINE, false, 0.0, diffuse_bounce,
                                   specular_bounce);
}
