// Bounce light's probe atlas management passes: atlas clear, toroidal cell reset, deterministic
// priority scheduling, probe state/offset update, irradiance integration, and moment integration.
// bounce.slang defines the shared atlas layout and structs; trace.slang's `probes_main` traces
// the primary and emitter NEE rays between `schedule_main` and `states_main`.
//
// Pass order each frame, `seen_main` in the frame before:
// 1. `clear_main` (first frame / full reset): zeroes irradiance, distances, states and sky shares atlases.
// 2. `entering_main` (when `cascade_mask != 0`): resets newly wrapped or reset cells in states.
// 3. `schedule_main` (1 workgroup, deterministic): fills `selected` with the pairs due, those that enter
//    first, then those that warm and those that the view reads (`Due`), and counts them in `control`.
//    Then `ways_main` draws the ways of each selected probe's rays aimed round the lamps.
// 4. `probes_main` (in trace.slang): traces 64 rays spread evenly, 16 aimed ones and 16 NEE rays.
// 5. `states_main` (runs BEFORE irradiance & distances): stabilizes probe offsets and open-air
//    hysteresis, writes updated states, and packs `(active, reset_age, age)` into `selected.y`.
// 6. `irradiance_main` & `distances_main`: skip OFF probes completely, integrate interior texels
//    into linear-space running means + sqrt storage encoding / moments of nearness, and mirror
//    the moments' 1-texel octahedral borders. While the lights or the meshes change,
//    `irradiance_main` finds what changed, and the probes that must warm anew.

#include "shading.slang"

[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];
[[vk::binding(2, 0)]] [format("rgba8")] RWTexture2DArray<float4> shares[];

[[vk::push_constant]] ConstantBuffer<ProbesPush> push;

// Maximum offset from cell center in cell units, distance cosine exponent, and relocation cutoff.
static const float MAX_OFFSET = 0.45;
static const float DISTANCE_POWER = 64.0;
// Where a probe stands, in cells: `WALL_STAND` off a wall that's within `WALL_REACH`, which
// `WALL_RAYS` of its rays hit, and at least `NEAREST_THING` off anything else.
//
// Shading reads light on surfaces only, and between a wall and the probes before it there's nothing
// to interpolate. So the light on a wall is what its probes find where they stand. A probe half a
// cell off is nearer all that lights the wall, and finds too much light in every room.
static const float WALL_STAND = 0.2;
static const float WALL_REACH = 1.1;
static const float WALL_MOVE = 0.8;
static const uint WALL_RAYS = 6;
// The walls it keeps for shading (`past_walls`) must lie closer than the one it stands by, whose hits by
// an edge can be of both faces, and its plane neither's. In cells:
// - How near the plane through three of its hits another must be to share it, and how many must, at least.
// - How far past that plane a wall that isn't flat may go.
// - How far past the first wall's plane its farthest hit may be, where no plane is shared so.
// - How near a kept wall, before it and past it, a ray must end for it to be there still. Where none does,
//   it has gone if so many go through it within `THROUGH_REACH`, by `THROUGH`. A wall that went and came
//   by a ray or two would flicker, as by bottles.
// - How many rays must share a plane for a settled probe to take it.
static const float SHARED = 0.01;
static const uint SHARED_BY = 4;
static const float NOT_FLAT = 0.03;
static const float WALL_FLAT = 0.05;
static const float2 STILL_THERE = float2(0.05, 0.02);
static const float THROUGH = 0.1;
static const float THROUGH_REACH = 1.5;
static const uint GONE_BY = 8;
static const uint TAKEN_BY = 8;
static const float NEAREST_THING = 0.15;
// The least a probe moves for that.
static const float LEAST_MOVE = 0.05;
// The updates in which a probe takes its place, so that settled ones never jitter
// on rotated rays (backface inside-geometry culling remains active at all ages).
static const float RELOCATE_MAX_AGE = 4.0;
// How far updates 2 to `STEPPED` of a probe step from what it held toward the light they find. They step
// past it, because that light has yet to bounce on.
//
// - Light bounces on by a share from 0.7 of itself, where white surfaces surround it, to -0.35, where
//   it goes back and forth between a floor and a ceiling. Under a step of 1.48, 2 / (1 + 0.35), each
//   brings all of it nearer, in whatever order probes take them.
// - At 0.7, four steps leave 9% of the light to find, where steps of 1 leave 17%.
// - Longer steps magnify the noise of an update's rays. The Chebyshev iteration's, up to 2.9, would
//   leave 2% to find if there were none. But the lab's cloth settled 7% too bright by them, and took
//   2,000 frames to lose it.
static const float STEP = 1.35;
static const float STEPPED = 5.0;
// How steeply an update after those outweighs the ones before it: the `n`th weighs as n^(NEWER - 1).
// So the mean forgets what the probe held before its neighbors' light had all arrived, and still
// converges. At 2.5 it would forget a little sooner, but a still view flickers for longer.
static const float NEWER = 2.0;
// The most of what a warm probe holds that an update replaces. Its light shows by then, and flickers by
// what one update's few rays find.
static const float WARM_STEP = 1.0 / 12.0;

// What update `age` takes of a probe's running mean of bounced light.
float bounced_share(float age) {
    if (age <= STEPPED) {
        return age < 2.0 ? 1.0 : STEP;
    }
    float share = NEWER / (age - STEPPED + NEWER);
    return age <= WARM_AGE ? share : min(share, WARM_STEP);
}

// Once the lights have changed, a probe traces its last update's rays again (`RELIT_FOLLOWS`), and what it
// holds changes by as much as what they find. So it follows a lamp that dims at once, and one that's too
// far to light it leaves it as it was.
//
// One update alone can't say: where a patch of sun lights a room, half the updates are 20% off by chance,
// since few of their rays find it. Its own rays find as much of the patch each time.
//
// The share of a probe's light that must change for it to follow: less is the probes round it settling.
static const float LEAST_CHANGE = 0.005;
// The change, as a share of the light that's there now, from which a probe warms anew: what it held tells
// little of what it now sees.
static const float ANEW = 1.0 / 3.0;
// One with fewer updates than `LATELY` warmed lately, maybe as light was still leaving the room, and then
// holds too much. It starts over once more where its light changes by `STILL_CHANGES` and is off by
// `LATELY_OFF` from what its rays find. At a change of 2%, the noise of the probes round it did so too, and
// left a room 10% uneven while a lamp outside it flickered.
static const float LATELY = 20.0;
static const float STILL_CHANGES = 0.05;
static const float LATELY_OFF = 0.1;
// As the sun comes, goes or jumps, rays that missed its patch before say nothing. So probes look by new
// rays, and one warms anew whose light is off by this share from what those find.
//
// Those that do wait until every probe has been looked at (`RELIT_WARMS`), and then warm in step, as
// after a cut: a lamp's light has to bounce between all the probes of a room.
static const float RELIT = 0.2;
// Where meshes came or went, the rays that must reach elsewhere than a probe's distances say, by this
// many cells and twice their spread, for it to start from nothing: it sees through what's new.
static const uint REBUILT_RAYS = 6u;
static const float REBUILT_REACH = 0.3;
// There, the least share of the sky by which what a probe sees of it changes: four of an update's rays.
static const float LEAST_SKY = 1.0 / 16.0;
// And the least part of the sky a probe saw, or sees now, that must have gone or come for its shares of
// the sky by direction to start over from its last rays: four of them in the open. One update's rays
// are noisy, so for less the mean finds the change by new ones.
static const float SHARES_ANEW = 1.0 / 8.0;
// No look says when a door closes or a wall starts to glow. So each probe weighs its last updates' mean,
// over some `RECENT` of them, against what it holds, and by how much its updates differ from one to the
// next. Where the two are `SURELY` times as far apart as that noise takes such a mean, and by `DRIFTS` of
// the light, its light has changed. It then counts as one just warm, whose next updates come first and
// outweigh what it held.
//
// By a model of rooms lit by a patch of sun, a window or all round, it never starts for noise. A test of
// one update can't tell the two apart (`RELIT`).
static const float RECENT = 8.0;
static const float SURELY = 4.0;
static const float DRIFTS = 0.05;
// The updates over which the noise averages, and those it takes to know it.
static const float NOISE_RECENT = 16.0;
static const float NOISE_KNOWN = 24.0;
// The light, as the exposure shows it, below which a probe's is as good as dark, and mostly noise.
static const float RELIT_DARK = 0.005;

// Whether a probe of state `state` traces its last rays again in this update.
bool follows(ProbeUpdate update, float state) {
    return state >= WARM_AGE && (update.relit & RELIT_FOLLOWS) != 0u;
}

// The last cascade, whose probes are kept in open air too.
static const uint COARSEST = PROBE_CASCADES - 1u;

// Scheduler workgroup width and contiguous pairs scanned per thread.
static const uint SCHED_THREADS = 256u;
static const uint PAIRS_PER_THREAD = (TOTAL_PROBE_PAIRS + SCHED_THREADS - 1u) / SCHED_THREADS;

// `x`, from 0 to `BRIGHTEST`, as one of the two halves round it, by chance `u`, from 0 to 1, so that
// the mean is `x`. Rounded to the nearest, a small step toward new light would be lost.
float4 dithered_half(float4 x, float4 u) {
    float4 c = clamp(x, 0.0, BRIGHTEST);
    uint4 kept = (asuint(c) + uint4(u * 8191.0)) & ~0x1FFFu;
    return select(c < 6.103515625e-5, floor(c * 16777216.0 + u) / 16777216.0, asfloat(kept));
}

// Four chances for texel `texel` of an atlas at `seed`, from 0 to 1, by pcg3d (Jarzynski and Olano,
// 2020).
float4 chances(uint2 texel, uint seed) {
    uint3 v = uint3(texel, seed) * 1664525u + 1013904223u;
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    v ^= v >> 16u;
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    return float4(uint4(v, v.x ^ v.y) >> 8u) / 16777216.0;
}

// Bitwise finiteness checks immune to driver fast-math folding.
bool all_finite4(float4 v) {
    return all((asuint(v) & 0x7F800000u) != 0x7F800000u);
}

bool all_finite2(float2 v) {
    return all((asuint(v) & 0x7F800000u) != 0x7F800000u);
}

// Zeroes irradiance and the guides (`768x4608`), distances (`768x4608`), states (`96x1728`) and the
// sky's shares (`384x2304`) in one dispatch.
[shader("compute")]
[numthreads(8, 8, 1)]
void clear_main(uint3 id: SV_DispatchThreadID) {
    ProbeUpdate update = *push.update;
    uint2 p = id.xy;
    if (p.x < PAIR_COLUMNS * DISTANCES_TILE && p.y < PROBE_ROWS * PROBE_CASCADES * DISTANCES_TILE) {
        storage[update.distances_storage][uint3(p, 0u)] = float4(0.0);
    }
    if (p.x < PROBE_COLUMNS * IRRADIANCE_TILE
        && p.y < 2u * PROBE_ROWS * PROBE_CASCADES * IRRADIANCE_TILE) {
        storage[update.irradiance_storage][uint3(p, 0u)] = float4(0.0);
    }
    if (p.x < PROBE_COLUMNS && p.y < 6u * PROBE_ROWS * PROBE_CASCADES) {
        storage[update.states_storage][uint3(p, 0u)] = float4(0.0);
    }
    if (p.x < PAIR_COLUMNS * SHARES_SIDE && p.y < PROBE_ROWS * PROBE_CASCADES * SHARES_SIDE) {
        shares[push.shares][uint3(p, 0u)] = float4(0.0);
    }
}

// Resets newly wrapped cells (or all cells when `moved[c].w == 1`) for cascades in `cascade_mask`, and
// those turned off in open air of a cascade that has become the coarsest, which keeps them on. Where
// one no longer is, settled probes get half a frame of age, by which their next update turns off
// those in open air. Until then they light the view as they did.
[shader("compute")]
[numthreads(64, 1, 1)]
void entering_main(uint3 id: SV_DispatchThreadID) {
    ProbeUpdate update = *push.update;
    uint per_cascade = PROBE_PAIRS * 2u;
    uint cascade = id.x / per_cascade;
    uint index = id.x % per_cascade;
    if (cascade >= PROBE_CASCADES) {
        return;
    }
    if ((push.cascade_mask & (1u << cascade)) == 0u) {
        return;
    }
    uint3 wraps = update.wraps[cascade].xyz;
    int3 now = int3((probe_slot(index) + PROBES - wraps % PROBES) % PROBES);
    int4 moved = update.moved[cascade];
    int3 before = now + moved.xyz;
    uint3 at = uint3(probe_texel(update.wraps[cascade].w, index), 0u);
    bool resets = moved.w == 1 || any(before < 0) || any(before >= int3(PROBES));
    float4 state = storage[update.states_storage][at];
    if (resets || (cascade == COARSEST && state.w <= -1.5)) {
        storage[update.states_storage][at] = float4(0.0);
    } else if (moved.w == 2 && state.w >= WARM_AGE) {
        storage[update.states_storage][at] = float4(state.xyz, floor(state.w) + 0.5);
    }
    // A reset starts `ProbeUpdate::seed` over, so what the view read before it would soon pass for what it
    // reads now.
    if (moved.w == 1 && index % 2u == 0u) {
        uint3 turns_at = uint3(turns_texel(update.wraps[cascade].w, index / 2u), 0u);
        storage[update.states_storage][turns_at] = float4(0.0);
    }
}

// The pixels between the points that `seen_main` reads, each way (`SEEN_STRIDE` in src/bounce_light.rs).
static const uint SEEN_STRIDE = 8u;

// Marks the pairs of probes that the view shades what's opaque by, for the frames after to update more
// often: those round every eighth pixel's point each way, in the finest cascade that lights it, and in
// coarser ones where that one fades out or still warms.
[shader("compute")]
[numthreads(8, 8, 1)]
void seen_main(uint3 thread: SV_DispatchThreadID) {
    ProbesView view = *push.view;
    uint2 pixel = thread.xy * SEEN_STRIDE + SEEN_STRIDE / 2u;
    if (any(pixel >= view.size)) {
        return;
    }
    float depth = textures[view.depth].Load(int3(int2(pixel), 0)).r;
    // Reversed depth: 0 is the farthest, the sky or the clear color.
    if (!(depth > 0.0)) {
        return;
    }
    float2 clip = (float2(pixel) + 0.5) / float2(view.size) * 2.0 - 1.0;
    float4 point = mul(view.world_from_clip, float4(clip, depth, 1.0));
    float3 world = point.xyz / point.w;
    float3 toward = normalize(view.eye - world);
    ProbeUpdate update = *push.update;
    float stamp = turns_stamp(update.seed);
    for (uint c = 0u; c < PROBE_CASCADES; c++) {
        float4 corner = update.corners[c];
        if (!(corner.w > 0.0)) {
            continue;
        }
        // As shading looks from off the surface, whose normal depth doesn't tell.
        float3 local = (world - corner.xyz) / corner.w + toward * (NORMAL_BIAS + VIEW_BIAS);
        float3 base = floor(local);
        // NaN fails the test too.
        if (!(all(base >= 0.0) && all(base <= float3(PROBES) - 2.0))) {
            continue;
        }
        uint slot = update.wraps[c].w;
        bool lights = false;
        bool warms = false;
        for (uint i = 0u; i < 8u; i++) {
            uint3 p = uint3(base) + uint3(i & 1u, (i >> 1u) & 1u, i >> 2u);
            uint index = probe_index((update.wraps[c].xyz + p) % PROBES);
            float state = storage[update.states_storage][uint3(probe_texel(slot, index), 0u)].w;
            lights = lights || state > 0.0;
            warms = warms || (state >= 0.0 && state < WARM_AGE);
            uint3 at = uint3(turns_texel(slot, index / 2u), 0u);
            float4 turns = storage[update.states_storage][at];
            if (turns.x != stamp) {
                storage[update.states_storage][at] = float4(stamp, turns.yzw);
            }
        }
        float3 from_edges = min(local, float3(PROBES) - 1.0 - local);
        bool whole = all(from_edges >= EDGE_FADE_CELLS);
        if (whole && lights && !warms) {
            return;
        }
    }
}

// The frames for which a pair stays seen after the view read it, over which TAA's offsets and what
// moves pass by.
static const uint SEEN_FRAMES = 4u;
// The updates from which a probe's light is no longer uneven where a patch of sun or a window lights it:
// by a model it's 18% off at 10 of them, and 6% at 32. After a reset, light counts as settled once those
// that the view reads have had as many.
static const float REFINED_AGE = 32.0;
// How often settled pairs update, as shares of each other: a pair that the view reads, one that it
// doesn't, whose light only reaches the view over another bounce, and one that's off, which looks for
// what has moved near it.
static const float SEEN_RATE = 8.0;
static const float UNSEEN_RATE = 1.0;
static const float OFF_RATE = 0.25;

// Probes with fewer updates take them in step (`STEPPED`), whether the view reads them or not.
static const float KEPT_IN_STEP = STEPPED + 1.0;

// In which order pairs update, by keys, the least first:
// - `KEY_ENTERS` on: those with a probe that has yet to update, the coarsest cascade's first.
// - `KEY_STEPS` on: those that take their first five updates, an update apart. So the light that bounces
//   on between them arrives in step.
// - `KEY_WARMS` on: those that the view reads and that warm still.
// - `KEY_REFINES` on: warm ones that the view reads and that are still noisy, the newest first.
// - `KEY_DUE` on: the rest, by how long ago they last updated and how often they're to. An eighth of an
//   octave of that has a key of its own, so each kind takes its turns evenly. Those that the view doesn't
//   read and that still warm come first.
// - `KEYS` is none's: a pair that waits.
static const uint KEY_ENTERS = 0u;
static const uint KEY_STEPS = KEY_ENTERS + PROBE_CASCADES;
static const uint KEY_WARMS = KEY_STEPS + 5u;
static const uint KEY_REFINES = KEY_WARMS + 2u;
static const uint KEY_DUE = KEY_REFINES + 11u;
static const uint KEYS = KEY_DUE + 128u;

// What the scheduler makes of a pair.
struct Due {
    uint key;
    // Whether one of its probes is on, has yet to update, or warms, by which light counts as unsettled.
    bool active;
    bool enters;
    bool warms;
    // Whether the view reads it, and how many updates its newest probe that's on has had.
    bool seen;
    float age;
};

Due due_of(ProbeUpdate update, uint g) {
    Due due = {};
    due.key = KEYS;
    uint cascade = g / PROBE_PAIRS;
    if (g >= TOTAL_PROBE_PAIRS || !(update.corners[cascade].w > 0.0)) {
        return due;
    }
    Texture2D states = textures[update.states_sampled];
    uint pair = g - cascade * PROBE_PAIRS;
    uint slot = update.wraps[cascade].w;
    float4 first = states.Load(int3(probe_texel(slot, pair * 2u), 0));
    float4 second = states.Load(int3(probe_texel(slot, pair * 2u + 1u), 0));
    float2 ages = float2(all_finite4(first) ? first.w : 0.0, all_finite4(second) ? second.w : 0.0);
    float2 turns = states.Load(int3(turns_texel(slot, pair), 0)).xy;
    uint waited = turns_since(update.seed, turns.y);
    due.seen = turns.x >= 1.0 && turns_since(update.seed, turns.x) <= SEEN_FRAMES;
    due.active = any(ages > 0.0);
    due.enters = any(ages == 0.0);
    due.age = min(ages.x > 0.0 ? ages.x : MOST_COUNTED, ages.y > 0.0 ? ages.y : MOST_COUNTED);
    due.warms = !due.enters && due.age < (due.seen ? WARM_AGE : KEPT_IN_STEP);

    if ((update.relit & RELIT_LOOKS) != 0u) {
        // Each looks once, those that are off last. Those that start from nothing wait for the others.
        bool looks = (update.relit & RELIT_REBUILT) != 0u || due.active;
        uint order = !due.active ? 2u : due.seen ? 0u : 1u;
        due.key = looks && waited > update.looked ? KEY_DUE + order : KEYS;
        return due;
    }
    if (due.enters) {
        due.key = KEY_ENTERS + PROBE_CASCADES - 1u - cascade;
        return due;
    }
    uint age = uint(due.age);
    if (due.warms) {
        due.key = due.age < KEPT_IN_STEP ? KEY_STEPS + max(age, 1u) - 1u : KEY_WARMS + (age - 6u) / 2u;
        return due;
    }
    if (due.age < WARM_AGE) {
        due.key = KEY_DUE;
        return due;
    }
    if ((update.relit & RELIT_RENEWS) != 0u) {
        due.key = waited == 1u ? KEY_DUE : KEYS;
        return due;
    }
    // Tracing its last rays again makes a probe no older.
    if (due.seen && due.active && due.age < REFINED_AGE && (update.relit & RELIT_WARMS) == 0u) {
        due.key = KEY_REFINES + (age - 10u) / 2u;
        return due;
    }
    float rate = !due.active ? OFF_RATE : due.seen ? SEEN_RATE : UNSEEN_RATE;
    float overdue = log2(max(float(waited), 1.0) * rate / OFF_RATE);
    due.key = KEYS - 1u - min(uint(8.0 * overdue), KEYS - 1u - KEY_DUE);
    return due;
}

// How many pairs have each key.
groupshared uint sched_keyed[KEYS];
// Pairs that are active, that enter, that enter or warm, that are active and do neither, that the view
// reads, and those of them that are young.
groupshared uint sched_active;
groupshared uint sched_enters;
groupshared uint sched_unsettled;
groupshared uint sched_settled;
groupshared uint sched_seen;
groupshared uint sched_young;
// The first key of those that warm, and of the rest, whose pairs don't all update, and how many of them
// do; and how many pairs of lesser keys all do.
groupshared uint2 sched_warming;
groupshared uint2 sched_rest;
groupshared uint sched_whole;
// Prefix sums of a thread's pairs whose keys' pairs all update, and of those of the two keys above.
groupshared uint3 sched_before[SCHED_THREADS];

// The first key from `from` to below `to` of which `most` pairs don't take all, less those of lesser
// keys, and how many they do take.
uint2 cut_off(uint from, uint to, uint most) {
    uint left = most;
    for (uint key = from; key < to; key++) {
        if (sched_keyed[key] > left) {
            return uint2(key, left);
        }
        left -= sched_keyed[key];
    }
    return uint2(to, 0u);
}

// Whether every pair of key `key` updates.
bool taken_whole(uint key) {
    return key < sched_warming.x || (key >= KEY_REFINES && key < sched_rest.x);
}

// Deterministically selects up to `pair_budget` pairs, those of the least keys (`Due`).
// - Those that enter or warm may take all of the budget, and the rest what's steady.
// - While the lights change, a third of the budget is the settled ones', as far as there are, or probes
//   that keep warming anew, as round a lamp that blinks, would leave them none.
// - Of the last key, those of the least places go first. Those left are the first of the next frame.
[shader("compute")]
[numthreads(SCHED_THREADS, 1, 1)]
void schedule_main(uint3 local: SV_GroupThreadID) {
    ProbeUpdate update = *push.update;
    uint t = local.x;
    uint first = t * PAIRS_PER_THREAD;
    if (t < KEYS) {
        sched_keyed[t] = 0u;
    }
    if (t == 0u) {
        sched_active = 0u;
        sched_enters = 0u;
        sched_unsettled = 0u;
        sched_settled = 0u;
        sched_seen = 0u;
        sched_young = 0u;
    }
    GroupMemoryBarrierWithGroupSync();

    for (uint i = 0u; i < PAIRS_PER_THREAD; i++) {
        Due due = due_of(update, first + i);
        if (due.key < KEYS) {
            InterlockedAdd(sched_keyed[due.key], 1u);
        }
        if (due.active) {
            InterlockedAdd(sched_active, 1u);
        }
        if (due.enters) {
            InterlockedAdd(sched_enters, 1u);
        }
        if (due.enters || due.warms) {
            InterlockedAdd(sched_unsettled, 1u);
        } else if (due.active) {
            InterlockedAdd(sched_settled, 1u);
        }
        if (due.active && due.seen) {
            InterlockedAdd(sched_seen, 1u);
            if (due.age < REFINED_AGE) {
                InterlockedAdd(sched_young, 1u);
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (t == 0u) {
        // Until every probe has entered, light doesn't bounce, and all but those that enter wait.
        bool enters = update.bouncing == 0u && sched_enters > 0u;
        uint warms = enters ? KEY_STEPS : KEY_REFINES;
        uint warming = 0u;
        uint rest = 0u;
        for (uint key = 0u; key < KEYS; key++) {
            if (key < warms) {
                warming += sched_keyed[key];
            } else if (!enters) {
                rest += sched_keyed[key];
            }
        }
        bool changes = (update.relit & (RELIT_LOOKS | RELIT_WARMS)) != 0u;
        uint kept = changes ? min(min(rest, sched_settled), update.pair_budget / 3u) : 0u;
        uint warm = min(warming, update.pair_budget - kept);
        uint steady = min(update.steady_budget, update.pair_budget);
        uint others = min(rest, max(kept, max(steady, warm) - warm));
        sched_warming = cut_off(0u, warms, warm);
        sched_rest = cut_off(KEY_REFINES, KEYS, others);
        sched_whole = warm - sched_warming.y + others - sched_rest.y;
    }
    GroupMemoryBarrierWithGroupSync();

    uint3 mine = uint3(0u);
    for (uint i = 0u; i < PAIRS_PER_THREAD; i++) {
        uint key = due_of(update, first + i).key;
        mine += uint3(taken_whole(key) ? 1u : 0u, key == sched_warming.x ? 1u : 0u,
                      key == sched_rest.x ? 1u : 0u);
    }
    sched_before[t] = mine;
    for (uint apart = 1u; apart < SCHED_THREADS; apart <<= 1u) {
        GroupMemoryBarrierWithGroupSync();
        uint3 before = t >= apart ? sched_before[t - apart] : uint3(0u);
        GroupMemoryBarrierWithGroupSync();
        sched_before[t] += before;
    }
    GroupMemoryBarrierWithGroupSync();

    uint3 at = t > 0u ? sched_before[t - 1u] : uint3(0u);
    uint selected_pairs = sched_whole + sched_warming.y + sched_rest.y;
    for (uint i = 0u; i < PAIRS_PER_THREAD; i++) {
        uint g = first + i;
        Due due = due_of(update, g);
        uint dst = selected_pairs;
        if (taken_whole(due.key)) {
            dst = at.x++;
        } else if (due.key == sched_warming.x && due.key < KEY_REFINES) {
            uint place = at.y++;
            dst = place < sched_warming.y ? sched_whole + place : selected_pairs;
        } else if (due.key == sched_rest.x && due.key < KEYS) {
            uint place = at.z++;
            dst = place < sched_rest.y ? sched_whole + sched_warming.y + place : selected_pairs;
        }
        if (dst >= selected_pairs) {
            continue;
        }
        uint cascade = g / PROBE_PAIRS;
        uint pair = g - cascade * PROBE_PAIRS;
        uint slot = update.wraps[cascade].w;
        uint turns = 0u;
        for (uint half = 0u; half < 2u; half++) {
            uint index = pair * 2u + half;
            Texture2D states = textures[update.states_sampled];
            float4 loaded = states.Load(int3(probe_texel(slot, index), 0));
            float state = all_finite4(loaded) ? loaded.w : 0.0;
            // A settled one's turns run on from its last. Its count goes back as its light changes, and
            // while lights keep changing would have it take the same few turns again.
            uint turn = uint(states.Load(int3(record_texel(slot, index), 0)).w + 0.5);
            if (!follows(update, state)) {
                uint next = turn_of(update, state);
                bool runs = state >= WARM_AGE && (update.relit & RELIT_WAITS) == 0u;
                turn = runs ? max(next, uint(counted(float(turn)))) : next;
            }
            turns |= turn << (16u * half);
        }
        push.selected[dst] = uint4((cascade << 16u) | pair, 0u, turns,
                                   due.seen ? update.history : update.unseen_history);
    }

    // Write `control` unconditionally from the return block across all lanes so AMD's driver
    // (25.10.30.02) never drops the pushed pointer behind `if (t == 0)` (exposure.slang). Every
    // thread targeting a lane writes the exact same deterministic value.
    uint lane = t & 7u;
    uint word = select(lane == 0u, selected_pairs,
                select(lane == 1u, sched_unsettled,
                select(lane == 2u, sched_active,
                select(lane == 3u, sched_enters,
                select(lane == 4u, sched_seen, select(lane == 5u, sched_young, 0u))))));
    uint old;
    InterlockedExchange(((uint*)push.control)[lane], word, old);
}

// The lamps a selected probe's rays are aimed round.
groupshared Lamps ways_lamps;

// Draws the ways of a selected probe's aimed rays, each past a lamp, where one is near enough.
[shader("compute")]
[numthreads(AIMED_RAYS, 1, 1)]
void ways_main(uint3 group: SV_GroupID, uint3 local: SV_GroupThreadID) {
    uint pair_idx = group.x >> 1u;
    uint half = group.x & 1u;
    if (pair_idx >= push.control[0].x) {
        return;
    }
    ProbeUpdate update = *push.update;
    uint4 selected = push.selected[pair_idx];
    uint cascade = selected.x >> 16u;
    uint slot = update.wraps[cascade].w;
    uint probe_idx = (selected.x & 0xFFFFu) * 2u + half;
    float4* mine = push.nee + (pair_idx * 2u + half) * NEE_STRIDE;
    if (local.x == 0u) {
        float4 corner = update.corners[cascade];
        uint3 at = (probe_slot(probe_idx) + PROBES - update.wraps[cascade].xyz % PROBES) % PROBES;
        float4 state =
            textures[update.states_sampled].Load(int3(int2(probe_texel(slot, probe_idx)), 0));
        float3 offset = all_finite4(state) ? state.xyz : float3(0.0);
        ways_lamps = lamps_round(push.frame, corner.xyz + (float3(at) + offset) * corner.w);
        for (uint k = 0u; k < LAMPS_ROUND; k++) {
            mine[AIMED_LAMPS + k] = float4(ways_lamps.between[k], ways_lamps.share[k]);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    uint place = probe_place(slot, probe_idx);
    float3 u = r3_point(place ^ 0x5A5A5A5Au, half_turn(selected, half) * AIMED_RAYS + local.x);
    float3 way;
    bool aims = round_lamp(ways_lamps, u, way);
    mine[AIMED_WAYS + local.x] = float4(way, aims ? 1.0 : 0.0);
}

// Reduction scratch for `states_main` (64 rays per probe).
groupshared float4 st_prev;
groupshared uint st_backs[RAYS];
groupshared float st_min_front[RAYS];
groupshared uint st_min_front_ray[RAYS];
groupshared float st_min_back[RAYS];
groupshared uint st_min_back_ray[RAYS];
groupshared float st_far_front[RAYS];
groupshared uint st_far_front_ray[RAYS];
groupshared float st_near[RAYS];
groupshared float2 st_nears;
// Walls near the probe: the way to each, and how far it is, by the nearest ray that hits it, and then
// by the plane through all its hits. Those are summed in cells: their parts' squares, the products of
// two parts (yz, zx and xy) and the parts.
groupshared float4 st_wall;
groupshared float3 st_squares[RAYS];
groupshared float3 st_products[RAYS];
groupshared float3 st_parts[RAYS];
groupshared uint st_on_wall[RAYS];
// How far past the wall's plane its farthest hit is.
groupshared float st_past_wall[RAYS];
// Where each ray ends on something's front, in cells from the probe, or far off. The plane through that and
// its two nearest such ends, which of all is on the most of them, and how far past it others go.
groupshared float3 st_ends[RAYS];
groupshared float4 st_plane[RAYS];
groupshared uint st_votes[RAYS];
groupshared uint st_best[RAYS];
groupshared float st_past[RAYS];
// The walls the probe keeps (`wall_texel`), and how many of its rays end on each and go through it.
groupshared float4 st_kept[2];
groupshared uint4 st_on_kept[RAYS];
groupshared float st_off_wall[RAYS];
groupshared uint st_off_wall_ray[RAYS];

// How far a ray of `reach` (`probe_light`) reaches in cells, `inv_spacing` a unit, at most
// `MOST_NORM`. A back face counts as nearer than it is, so what's behind it stays hidden.
float reach_cells(float reach, float inv_spacing) {
    float cells = reach >= SKY_MISS_THRESHOLD ? MOST_NORM
        : (reach < 0.0 ? -0.2 * reach : reach) * inv_spacing;
    return min(cells, MOST_NORM);
}

// How far a ray of reach `reach` goes within two cells, 0 to 1: shading reads no probe's distances past
// that. The rays of a record end where they did unless something came or went, so their mean says
// whether it did. It must by `SHIFTS`: by a third of a cell in six rays.
static const float SHIFTS = 6.0 * 0.3 / (2.0 * float(RAYS));

float near_reach(float reach, float spacing) {
    return min(reach_cells(reach, 1.0 / spacing), 2.0) / 2.0;
}

// Whether ray `way`, of reach `reach`, hits the wall at `wall`, a way and how far it is, to within a
// tenth of `spacing`.
bool on_wall(float4 wall, float3 way, float reach, float spacing) {
    float toward = dot(way, wall.xyz);
    return toward > 0.2 && abs(toward * reach - wall.w) < 0.1 * spacing;
}

// The wall through the hits near the one at `wall` that sum to `squares`, `products` and `parts`, by
// least squares, or `wall` itself where they're too close together, or on no one plane.
//
// The nearest ray leans some 10 degrees off a wall's normal. The plane across it misses hits farther
// along the wall, so where a floor takes most rays too few are left to count, and probes beside each
// other would stand 0.2 or 0.9 cells off by luck.
float4 wall_through(float4 wall, float3 squares, float3 products, float3 parts, float spacing) {
    float3 x = float3(squares.x, products.z, products.y);
    float3 y = float3(products.z, squares.y, products.x);
    float3 z = float3(products.y, products.x, squares.z);
    float3 across = cross(y, z);
    float whole = dot(x, across);
    float size = (squares.x + squares.y + squares.z) / 3.0;
    if (!(whole > 1e-4 * size * size * size)) {
        return wall;
    }
    // Points `p` of the wall `far` cells off along `way` are those where dot(p, way / far) is 1.
    float3 over = (parts.x * across + parts.y * cross(z, x) + parts.z * cross(x, y)) / whole;
    float far = 1.0 / length(over);
    float3 way = over * far;
    return dot(way, wall.xyz) > 0.7 && far * spacing < 1.01 * wall.w
        ? float4(way, far * spacing) : wall;
}

// Whether `plane`, a way and how far it is in cells, goes through `end` to within `SHARED`.
bool lies_on(float4 plane, float3 end) {
    return abs(dot(plane.xyz, end) - plane.w) < SHARED;
}

// The plane through where ray `r` ends and the two nearest other ends, its way from the probe, or 0 where
// they're nearly in line or it's farther than `WALL_REACH`.
float4 plane_by(uint r) {
    float3 end = st_ends[r];
    float2 least = float2(FARTHEST);
    uint2 near = uint2(r);
    for (uint k = 0u; k < RAYS; k++) {
        float3 off = st_ends[k] - end;
        float off2 = k == r ? FARTHEST : min(dot(off, off), FARTHEST);
        if (off2 < least.x) {
            least = float2(off2, least.x);
            near = uint2(k, near.x);
        } else if (off2 < least.y) {
            least.y = off2;
            near.y = k;
        }
    }
    if (!(least.y < FARTHEST)) {
        return float4(0.0);
    }
    float3 across = cross(st_ends[near.x] - end, st_ends[near.y] - end);
    float size = length(across);
    if (!(size > 0.05 * sqrt(least.x * least.y))) {
        return float4(0.0);
    }
    across *= (dot(across, end) < 0.0 ? -1.0 : 1.0) / size;
    float far = dot(across, end);
    return far < WALL_REACH ? float4(across, far) : float4(0.0);
}

// Updates probe offsets and active/OFF states BEFORE irradiance and distance integration, packing
// `(active, reset_age, age)` for both halves into `push.selected[pair_idx].y`.
[shader("compute")]
[numthreads(RAYS, 1, 1)]
void states_main(uint3 group: SV_GroupID, uint3 local: SV_GroupThreadID) {
    uint pair_idx = group.x;
    if (pair_idx >= push.control[0].x) {
        return;
    }
    ProbeUpdate update = *push.update;
    uint r = local.x;
    uint4 selected = push.selected[pair_idx];
    uint cascade = selected.x >> 16u;
    uint pair_in_c = selected.x & 0xFFFFu;
    uint slot = update.wraps[cascade].w;
    float spacing = max(update.corners[cascade].w, 1e-6);
    uint packed_flags = 0u;
    uint3 turns_at = uint3(turns_texel(slot, pair_in_c), 0u);
    uint3 nears_at = turns_at + uint3(1u, 0u, 0u);
    if (r == 0u) {
        st_nears = storage[update.states_storage][nears_at].xy;
    }

    for (uint half = 0u; half < 2u; half++) {
        uint probe_idx = pair_in_c * 2u + half;
        uint2 probe_xy = probe_texel(slot, probe_idx);
        uint place = probe_place(slot, probe_idx);
        uint turn = half_turn(selected, half);
        float3 rdir = ray_way(place, turn, r);
        if (r == 0u) {
            float4 loaded = storage[update.states_storage][uint3(probe_xy, 0u)];
            st_prev = all_finite4(loaded) ? loaded : float4(0.0);
            for (uint i = 0u; i < 2u; i++) {
                st_kept[i] = storage[update.states_storage][uint3(wall_texel(slot, probe_idx, i), 0u)];
            }
        }
        GroupMemoryBarrierWithGroupSync();

        float3 offset = st_prev.xyz;
        float off_len = length(offset);

        float reach = push.rays[(pair_idx * 2u + half) * ALL_RAYS + r].w;
        bool is_back = reach < 0.0;
        bool is_sky = reach >= SKY_MISS_THRESHOLD;
        bool is_front = reach >= 0.0 && !is_sky;

        st_ends[r] = is_front ? rdir * (reach / spacing) : float3(FARTHEST);
        for (uint i = 0u; i < 2u; i++) {
            float4 kept = st_kept[i];
            float toward = dot(rdir, kept.xyz);
            float past_it = dot(st_ends[r], kept.xyz) - kept.w;
            bool on = is_front && toward > 0.0 && past_it > -STILL_THERE.x && past_it < STILL_THERE.y;
            bool through = !is_back && toward * THROUGH_REACH > kept.w && toward > 0.0
                && (is_sky || past_it > THROUGH);
            st_on_kept[r][i] = on ? 1u : 0u;
            st_on_kept[r][i + 2u] = through ? 1u : 0u;
        }
        st_backs[r] = is_back ? 1u : 0u;
        st_min_front[r] = is_front ? reach : FARTHEST;
        st_min_front_ray[r] = r;
        st_min_back[r] = is_back ? (-reach) : FARTHEST;
        st_min_back_ray[r] = r;
        st_far_front[r] = is_front ? reach : (is_sky ? (MOST_NORM * spacing) : 0.0);
        st_far_front_ray[r] = r;
        st_near[r] = near_reach(reach, spacing) / float(RAYS);

        for (uint apart = RAYS / 2u; apart > 0u; apart >>= 1u) {
            GroupMemoryBarrierWithGroupSync();
            if (r < apart) {
                uint o = r + apart;
                st_near[r] += st_near[o];
                st_on_kept[r] += st_on_kept[o];
                st_backs[r] += st_backs[o];
                if (st_min_front[o] < st_min_front[r]) {
                    st_min_front[r] = st_min_front[o];
                    st_min_front_ray[r] = st_min_front_ray[o];
                }
                if (st_min_back[o] < st_min_back[r]) {
                    st_min_back[r] = st_min_back[o];
                    st_min_back_ray[r] = st_min_back_ray[o];
                }
                if (st_far_front[o] > st_far_front[r]) {
                    st_far_front[r] = st_far_front[o];
                    st_far_front_ray[r] = st_far_front_ray[o];
                }
            }
        }
        GroupMemoryBarrierWithGroupSync();

        // The two nearest walls, neither behind the other, and how many rays hit each.
        float4 walls[2];
        uint hits[2];
        float past[2];
        for (uint i = 0u; i < 2u; i++) {
            if (r == 0u) {
                uint nearest = i == 0u ? st_min_front_ray[0] : st_off_wall_ray[0];
                float dist = i == 0u ? st_min_front[0] : st_off_wall[0];
                st_wall = float4(ray_way(place, turn, nearest), dist);
            }
            GroupMemoryBarrierWithGroupSync();
            float3 hit = is_front && on_wall(st_wall, rdir, reach, spacing)
                ? rdir * (reach / spacing) : float3(0.0);
            st_squares[r] = hit * hit;
            st_products[r] = hit.yzx * hit.zxy;
            st_parts[r] = hit;
            for (uint apart = RAYS / 2u; apart > 0u; apart >>= 1u) {
                GroupMemoryBarrierWithGroupSync();
                if (r < apart) {
                    st_squares[r] += st_squares[r + apart];
                    st_products[r] += st_products[r + apart];
                    st_parts[r] += st_parts[r + apart];
                }
            }
            GroupMemoryBarrierWithGroupSync();
            if (r == 0u) {
                st_wall = wall_through(st_wall, st_squares[0], st_products[0], st_parts[0], spacing);
            }
            GroupMemoryBarrierWithGroupSync();
            walls[i] = st_wall;
            bool on = is_front && on_wall(walls[i], rdir, reach, spacing);
            st_on_wall[r] = on ? 1u : 0u;
            // What's along the wall is no other one, however far off.
            float toward = dot(rdir, walls[i].xyz);
            st_past_wall[r] = on ? max(toward * reach - walls[i].w, 0.0) : 0.0;
            bool off = is_front && abs(toward * reach - walls[i].w) >= 0.1 * spacing && toward < 0.5;
            st_off_wall[r] = off ? reach : FARTHEST;
            st_off_wall_ray[r] = r;
            for (uint apart = RAYS / 2u; apart > 0u; apart >>= 1u) {
                GroupMemoryBarrierWithGroupSync();
                if (r < apart) {
                    uint o = r + apart;
                    st_on_wall[r] += st_on_wall[o];
                    st_past_wall[r] = max(st_past_wall[r], st_past_wall[o]);
                    if (st_off_wall[o] < st_off_wall[r]) {
                        st_off_wall[r] = st_off_wall[o];
                        st_off_wall_ray[r] = st_off_wall_ray[o];
                    }
                }
            }
            GroupMemoryBarrierWithGroupSync();
            hits[i] = st_on_wall[0];
            past[i] = st_past_wall[0];
        }
        GroupMemoryBarrierWithGroupSync();

        // The two planes that the most hits share, the second of those not on the first.
        st_plane[r] = is_front ? plane_by(r) : float4(0.0);
        float4 shared_[2];
        uint votes[2];
        float beyond[2];
        for (uint i = 0u; i < 2u; i++) {
            float4 plane = st_plane[r];
            float4 first = i == 0u ? float4(0.0) : shared_[0];
            bool counts = any(plane.xyz != float3(0.0)) && !lies_on(first, st_ends[r]);
            uint on = 0u;
            for (uint k = 0u; k < RAYS && counts; k++) {
                on += lies_on(plane, st_ends[k]) && !lies_on(first, st_ends[k]) ? 1u : 0u;
            }
            st_votes[r] = on;
            st_best[r] = r;
            for (uint apart = RAYS / 2u; apart > 0u; apart >>= 1u) {
                GroupMemoryBarrierWithGroupSync();
                if (r < apart && st_votes[r + apart] > st_votes[r]) {
                    st_votes[r] = st_votes[r + apart];
                    st_best[r] = st_best[r + apart];
                }
            }
            GroupMemoryBarrierWithGroupSync();
            shared_[i] = st_votes[0] >= SHARED_BY ? st_plane[st_best[0]] : float4(0.0);
            votes[i] = st_votes[0];
            GroupMemoryBarrierWithGroupSync();
            float past_it = dot(shared_[i].xyz, st_ends[r]) - shared_[i].w;
            st_past[r] = is_front && past_it < NOT_FLAT ? max(past_it, 0.0) : 0.0;
            for (uint apart = RAYS / 2u; apart > 0u; apart >>= 1u) {
                GroupMemoryBarrierWithGroupSync();
                if (r < apart) {
                    st_past[r] = max(st_past[r], st_past[r + apart]);
                }
            }
            GroupMemoryBarrierWithGroupSync();
            beyond[i] = st_past[0];
            GroupMemoryBarrierWithGroupSync();
        }

        if (r == 0u) {
            uint backs = st_backs[0];
            float min_front = st_min_front[0];
            float3 min_front_dir = ray_way(place, turn, st_min_front_ray[0]);
            float min_back = st_min_back[0];
            float3 min_back_dir = ray_way(place, turn, st_min_back_ray[0]);
            float farthest_front_dist = st_far_front[0];
            float3 farthest_front_dir = ray_way(place, turn, st_far_front_ray[0]);

            float prev_state = st_prev.w;
            // Inside-geometry hysteresis: turn OFF at >= 16 backfaces (25%), stay OFF until <= 8
            // (12.5%) so probes straddling single-sided walls never flap across rotated ray sets.
            bool was_inside = prev_state > -1.5 && prev_state < 0.0;
            bool inside = was_inside ? (backs > 8u) : (backs >= 16u);
            bool active = false;
            bool reset_age = false;
            float next_state = prev_state;
            float3 new_offset = offset;

            if (inside) {
                float3 escape_dir =
                    farthest_front_dist > 0.25 * spacing ? farthest_front_dir : min_back_dir;
                float step_cells = farthest_front_dist > 0.25 * spacing
                    ? min(min_back / spacing + NEAREST_FACE, 0.5 * farthest_front_dist / spacing)
                    : (min_back / spacing + NEAREST_FACE);
                float3 cand = offset + escape_dir * step_cells;
                // Only attempt escape once from grid center (`off_len == 0.0`). On escape, leave
                // `active = false` and `next_state = 0.0` so `irradiance_main`/`distances_main` do
                // not write rays traced at the old inside-wall offset; `schedule_main` re-traces
                // the probe from `new_offset` immediately next frame. If still inside after
                // moving (`off_len > 0.0`), shut off cleanly as `-1.0`.
                bool escaped = (off_len == 0.0)
                            && (farthest_front_dist > 0.25 * spacing)
                            && (length(cand) <= MAX_OFFSET);
                if (escaped) {
                    new_offset = cand;
                    active = false;
                    reset_age = false;
                    next_state = 0.0;
                } else {
                    // Leave offset unchanged when unable to escape cleanly.
                    active = false;
                    next_state = -1.0;
                }
            } else {
                if (prev_state < RELOCATE_MAX_AGE) {
                    float3 cand = offset;
                    bool by_first = hits[0] >= WALL_RAYS && walls[0].w < WALL_REACH * spacing;
                    if (by_first) {
                        cand += walls[0].xyz * (walls[0].w / spacing - WALL_STAND);
                    }
                    // The second moves it along the first, so that what stands across from a wall
                    // doesn't draw it off the wall.
                    if (hits[1] >= WALL_RAYS && walls[1].w < WALL_REACH * spacing) {
                        float both = by_first ? dot(walls[0].xyz, walls[1].xyz) : 0.0;
                        float share = 1.0 - both * both;
                        float away = walls[1].w / spacing - WALL_STAND
                            - dot(walls[1].xyz, cand - offset);
                        if (share > 0.5) {
                            cand += (walls[1].xyz - both * walls[0].xyz) * (away / share);
                        }
                    }
                    if (hits[0] < WALL_RAYS && min_front < NEAREST_THING * spacing) {
                        cand -= min_front_dir * (NEAREST_THING - min_front / spacing);
                    }
                    cand = clamp(cand, -WALL_MOVE, WALL_MOVE);
                    if (length(cand - offset) > LEAST_MOVE) {
                        new_offset = cand;
                    }
                }
                bool relocated = any(new_offset != offset);
                // Past 1.8 to 3 cells from anything, a probe turns off: farther apart than an
                // update's rays stand at that distance. The coarsest cascade's stay on everywhere
                // outside walls.
                //
                // Only a warming one does, or one that the coarsest cascade kept on. Few of an update's
                // rays find what's thin, such as a lamp's cord, so a probe near it would go on and off
                // for good, and no view would settle.
                if (prev_state <= -1.5) {
                    if (cascade < COARSEST && !(min_front < 1.8 * spacing)) {
                        active = false;
                        reset_age = false;
                        next_state = -2.0;
                    } else if (relocated && off_len == 0.0) {
                        // First push-out from grid center: defer texel writes so next frame traces
                        // cleanly from `new_offset` instead of baking `prev_offset` rays.
                        active = false;
                        reset_age = false;
                        next_state = 0.0;
                    } else {
                        active = true;
                        reset_age = true;
                        next_state = 1.0;
                    }
                } else if (prev_state < 0.0) {
                    if (cascade < COARSEST && min_front > 3.0 * spacing) {
                        active = false;
                        reset_age = false;
                        next_state = -2.0;
                    } else if (relocated && off_len == 0.0) {
                        active = false;
                        reset_age = false;
                        next_state = 0.0;
                    } else {
                        active = true;
                        reset_age = true;
                        next_state = 1.0;
                    }
                } else {
                    bool decides = prev_state < WARM_AGE || prev_state != floor(prev_state);
                    if (cascade < COARSEST && decides && min_front > 3.0 * spacing) {
                        active = false;
                        reset_age = false;
                        next_state = -2.0;
                    } else if (prev_state == 0.0) {
                        if (relocated && off_len == 0.0) {
                            // First push-out from grid center: re-enter once from `new_offset`
                            // (`length(new_offset) >= 0.05 > 0.0` guarantees termination).
                            active = false;
                            reset_age = false;
                            next_state = 0.0;
                        } else {
                            active = true;
                            reset_age = true;
                            // The coarsest's open-air probes (> 3 cells from any geometry) stay active
                            // for sky visibility but mark settled on update 1 so warming budget
                            // goes to near-geometry probes.
                            next_state = (cascade == COARSEST && min_front > 3.0 * spacing)
                                ? WARM_AGE
                                : 1.0;
                        }
                    } else {
                        // Count updates monotonically so relocation never restarts warming or stalls
                        // settling; when relocated, skip this frame's texel write so `prev_offset`
                        // rays do not overwrite valid texels before next frame traces `new_offset`.
                        active = !relocated;
                        reset_age = false;
                        next_state =
                            follows(update, prev_state) ? prev_state : counted(prev_state);
                    }
                }
            }

            storage[update.states_storage][uint3(probe_xy, 0u)] = float4(new_offset, next_state);
            uint age_u = active ? clamp(uint(next_state + 0.5), 1u, history_of(selected)) : 1u;
            // Where rays traced again end elsewhere, something came or went near the probe. Only a look for
            // that asks: a body that walks by moves them too, and a lamp's looks would start it over.
            bool again = follows(update, prev_state);
            float near = st_nears[half];
            bool shifted = again && (update.relit & RELIT_REBUILT) != 0u
                && abs(st_near[0] - near) > SHIFTS;
            // As `irradiance_main` keeps their record.
            bool settled = again || ((update.relit & RELIT_WAITS) != 0u && next_state >= WARM_AGE
                                     && !reset_age);
            st_nears[half] = settled && !shifted ? near : st_near[0];
            // Its walls for shading, from where it stands now. It takes them as it takes its place, and then
            // keeps each while rays end on it, so that they hold still as it does. One that has gone, as where
            // a body stood, gives way to what's found. A look for what came takes them anew too, of a probe too
            // young to tell by its last rays.
            bool places = prev_state < RELOCATE_MAX_AGE || shifted
                || (prev_state < WARM_AGE && (update.relit & RELIT_REBUILT) != 0u);
            if (!inside) {
                float3 moved = new_offset - offset;
                // What this update found: planes that hits share, or the wall it stands by where few do, as of
                // rough or round ones. No wall is quite flat, so its plane goes past its farthest hit by half
                // of how far that is off. Else it would hide the probe from what's before the wall.
                float4 found[2];
                for (uint i = 0u; i < 2u; i++) {
                    bool by_hits = votes[i] >= (places ? SHARED_BY : TAKEN_BY)
                        && (i == 1u || 2u * votes[0] >= hits[0]);
                    bool stands = places && hits[i] >= WALL_RAYS && walls[i].w < WALL_REACH * spacing
                        && past[i] <= WALL_FLAT * spacing;
                    float4 fit = float4(walls[i].xyz, (walls[i].w + 3.0 * past[i]) / spacing);
                    found[i] = by_hits ? shared_[i] + float4(0.0, 0.0, 0.0, 1.5 * beyond[i])
                        : (stands ? fit : float4(0.0));
                    found[i].w -= dot(found[i].xyz, moved);
                    bool gone = st_on_kept[0][i] == 0u && st_on_kept[0][i + 2u] >= GONE_BY;
                    st_kept[i] = places || gone ? float4(0.0) : st_kept[i];
                }
                for (uint i = 0u; i < 2u; i++) {
                    for (uint k = 0u; k < 2u && all(st_kept[i].xyz == float3(0.0)); k++) {
                        bool taken = dot(st_kept[1u - i].xyz, found[k].xyz) > 0.9;
                        st_kept[i] = taken ? float4(0.0) : found[k];
                    }
                    uint3 wall_at = uint3(wall_texel(slot, probe_idx, i), 0u);
                    storage[update.states_storage][wall_at] = st_kept[i];
                }
            }
            uint half_flags = (active ? HALF_FLAG_ACTIVE : 0u)
                            | (reset_age ? HALF_FLAG_RESET_AGE : 0u)
                            | (again ? HALF_FLAG_FOLLOWS : 0u)
                            | (shifted ? HALF_FLAG_SHIFTED : 0u)
                            | ((age_u & HALF_AGE_MASK) << HALF_AGE_SHIFT);
            if (half == 0u) {
                packed_flags = half_flags & 0xFFFFu;
            } else {
                packed_flags |= (half_flags & 0xFFFFu) << 16u;
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (r == 0u) {
        push.selected[pair_idx].y = packed_flags;
        float4 turns = storage[update.states_storage][turns_at];
        storage[update.states_storage][turns_at] =
            float4(turns.x, turns_stamp(update.seed), turns.zw);
        float4 nears = storage[update.states_storage][nears_at];
        storage[update.states_storage][nears_at] = float4(st_nears, nears.zw);
    }
}

// Shared tile and preloaded rays for `irradiance_main`.
groupshared float4 irr_rays[ALL_RAYS];
groupshared float3 irr_dirs[ALL_RAYS];
// The sky's luminance along each ray, whether or not something hides it there.
groupshared float irr_sky[ALL_RAYS];
// The solid angle each ray stands for: 1 over how densely all the probe's rays together are drawn
// there. So a way both kinds find counts once (Veach and Guibas's balance heuristic).
groupshared float irr_over[ALL_RAYS];
groupshared float3 irr_nee_dir[NEE_RAYS];
groupshared float3 irr_nee_flux[NEE_RAYS];
groupshared float4 irr_tile[IRRADIANCE_TILE][IRRADIANCE_TILE];
// Each interior texel's luminance: what this update found, and what the probe held.
groupshared float2 irr_found[IRRADIANCE_TILE * IRRADIANCE_TILE];
// 1 for each ray that reaches elsewhere than the probe's distances say.
groupshared uint irr_moved[RAYS];

// What `record_texel` holds of an update's rays and its emitters' samples.
struct Record {
    float3 mean;
    float3 lean;
    float sky;
};

Record recorded(bool emitters) {
    Record found;
    found.mean = float3(0.0);
    found.lean = float3(0.0);
    for (uint r = 0u; r < ALL_RAYS; r++) {
        float reach = irr_rays[r].w;
        if (reach >= 0.0 && reach < SKY_MISS_THRESHOLD) {
            float3 light = finite(max(irr_rays[r].rgb, 0.0)) * (irr_over[r] / (4.0 * PI));
            found.mean += light;
            found.lean += irr_dirs[r] * luminance(light);
        }
    }
    for (uint i = 0u; emitters && i < NEE_RAYS; i++) {
        float3 light = irr_nee_flux[i] / (4.0 * PI * float(NEE_RAYS));
        found.mean += light;
        found.lean += irr_nee_dir[i] * luminance(light);
    }
    float2 sky = float2(0.0);
    for (uint r = 0u; r < RAYS; r++) {
        float reach = irr_rays[r].w;
        sky += reach < 0.0 ? 0.0 : irr_sky[r] * float2(reach >= SKY_MISS_THRESHOLD ? 1.0 : 0.0, 1.0);
    }
    // In halves, as the texels keep them. Were a store to round them, toward zero under KosmicKrisp, each
    // change would add its error to a probe's light, and a lamp that blinks leave a room ever brighter.
    float4 kept = dithered_half(float4(found.mean, sky.x / max(sky.y, 1e-20)), float4(0.0));
    found.mean = kept.rgb;
    found.sky = kept.a;
    found.lean = dithered_half(float4(abs(found.lean), 0.0), float4(0.0)).xyz * sign(found.lean);
    return found;
}

// How rough the sky's cube is read along a ray, so that no small bright cloud is hit or missed by
// chance: about as wide as the rays stand apart.
static const float SKY_ROUGHNESS = 0.2;
// The updates a guide remembers at most: what's small and bright, few updates find.
static const float GUIDE_HISTORY = 64.0;

// Integrates geometry-only irradiance (sqrt-encoded RGB) and sky visibility (A) for one selected
// probe (`IRRADIANCE_WAYS` squared), skipping OFF probes.
//
// Sky visibility is the share of the sky's cosine-weighted light that nothing hides, not of its
// directions, because a court open to the zenith sees none of a bright horizon.
[shader("compute")]
[numthreads(IRRADIANCE_TILE, IRRADIANCE_TILE, 1)]
void irradiance_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint pair_idx = group.x >> 1u;
    uint half = group.x & 1u;
    if (pair_idx >= push.control[0].x) {
        return;
    }
    uint4 sel = push.selected[pair_idx];
    uint half_flags = (half == 0u) ? (sel.y & 0xFFFFu) : (sel.y >> 16u);
    if ((half_flags & HALF_FLAG_ACTIVE) == 0u) {
        return;
    }
    bool reset_age = (half_flags & HALF_FLAG_RESET_AGE) != 0u;
    bool again = (half_flags & HALF_FLAG_FOLLOWS) != 0u;
    float age = float(max((half_flags >> HALF_AGE_SHIFT) & HALF_AGE_MASK, 1u));
    uint cascade = sel.x >> 16u;
    uint pair_in_c = sel.x & 0xFFFFu;
    uint probe_idx = pair_in_c * 2u + half;
    ProbeUpdate update = *push.update;
    uint slot = update.wraps[cascade].w;

    uint local_idx = thread.y * IRRADIANCE_TILE + thread.x;
    uint ray_base = (pair_idx * 2u + half) * ALL_RAYS;
    uint3 guide_at = uint3(guide_origin(slot, probe_idx) + thread.xy, 0u);
    float4 guided = storage[update.irradiance_storage][guide_at];
    guided = all_finite4(guided) ? max(guided, 0.0) : float4(0.0);
    uint nee_first = (pair_idx * 2u + half) * NEE_STRIDE;
    // A thread's even ray, and its aimed one.
    for (uint r = local_idx; r < ALL_RAYS; r += RAYS) {
        float3 way = r < RAYS
            ? ray_way(probe_place(slot, probe_idx), half_turn(sel, half), r)
            : push.nee[nee_first + AIMED_WAYS + r - RAYS].xyz;
        irr_rays[r] = push.rays[ray_base + r];
        irr_dirs[r] = way;
        float sky = 1.0;
        uint levels = push.frame.specular_levels;
        if (levels > 0u) {
            float3 light = cubes[push.frame.specular].SampleLevel(samplers[LINEAR_CLAMP],
                sky_way(push.frame.sky_turn, way), SKY_ROUGHNESS * float(levels - 1)).rgb;
            // A black sky's visibility is the share of its directions.
            sky = max(luminance(light), 1e-6);
        }
        irr_sky[r] = sky;
    }
    irr_moved[local_idx] = 0u;
    if ((update.relit & (RELIT_REBUILT | RELIT_FOLLOWS)) == RELIT_REBUILT) {
        float2 uv = tile_uv(pair_tile(slot, probe_idx), DISTANCES_SIDE, irr_dirs[local_idx],
                            DISTANCES_SIZE);
        float4 both =
            textures[update.distances_sampled].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0);
        float2 moments = half == 0u ? both.rg : both.ba;
        float spread = sqrt(max(moments.y - moments.x * moments.x, 0.0));
        float reach = reach_cells(irr_rays[local_idx].w, 1.0 / max(update.corners[cascade].w, 1e-6));
        irr_moved[local_idx] = abs(nearness_of(reach) - moments.x) > 2.0 * spread
            && abs(reach - cells_of(moments.x)) > REBUILT_REACH ? 1u : 0u;
    }
    if (update.emitter_count > 0u && local_idx < NEE_RAYS) {
        uint nee_base = nee_first + local_idx * 2u;
        irr_nee_dir[local_idx] = push.nee[nee_base].xyz;
        irr_nee_flux[local_idx] = finite(max(push.nee[nee_base + 1u].xyz, 0.0));
    }
    GroupMemoryBarrierWithGroupSync();

    Lamps lamps;
    for (uint k = 0u; k < LAMPS_ROUND; k++) {
        float4 lamp = push.nee[nee_first + AIMED_LAMPS + k];
        lamps.between[k] = lamp.xyz;
        lamps.share[k] = lamp.w;
    }
    bool aims = push.nee[nee_first + AIMED_WAYS].w > 0.0;
    for (uint r = local_idx; r < ALL_RAYS; r += RAYS) {
        float by_lamps = 0.0;
        if (aims) {
            lamp_peak(lamps, irr_dirs[r], by_lamps);
        }
        irr_over[r] = r >= RAYS && !aims
            ? 0.0 : 1.0 / (float(RAYS) / (4.0 * PI) + float(AIMED_RAYS) * by_lamps);
    }
    GroupMemoryBarrierWithGroupSync();

    // What this update's rays say comes by each cell of the texel, into the guide's mean.
    float4 came = float4(0.0);
    for (uint r = 0u; r < ALL_RAYS; r++) {
        uint2 cell = guide_cell(irr_dirs[r]);
        if (all(cell / 2u == thread.xy) && !(irr_rays[r].w < 0.0)) {
            float light = irr_rays[r].w >= SKY_MISS_THRESHOLD
                ? irr_sky[r] * push.frame.sky_luminance
                : luminance(finite(max(irr_rays[r].rgb, 0.0)));
            came[(cell.y & 1u) * 2u + (cell.x & 1u)] += light * irr_over[r];
        }
    }
    float learns = reset_age ? 1.0 : max(1.0 / age, 1.0 / GUIDE_HISTORY);
    storage[update.irradiance_storage][guide_at] = min(lerp(guided, came, learns), BRIGHTEST);

    uint2 tile_origin = probe_texel(slot, probe_idx) * IRRADIANCE_TILE;
    bool interior = all(thread.xy < IRRADIANCE_WAYS);
    float3 fresh = float3(0.0);
    float fresh_sky = 0.0;
    float3 kept = float3(0.0);
    float kept_sky = 0.0;
    float2 found_here = float2(0.0);
    if (interior) {
        float3 dir = irradiance_way(thread.xy);
        float3 geom_sum = float3(0.0);
        // What the ways round `dir` weigh, a cosine's over the hemisphere, less those that found a back
        // face, so that trapped rays never darken valid probes. Not the rays' own sum: that varies
        // with where the aimed ones went, as the light found does, and the mean of the ratio of two
        // such sums isn't the light's.
        float whole = PI;
        float sky_sum = 0.0;
        float sky_whole = 0.0;
        for (uint r = 0u; r < ALL_RAYS; r++) {
            float4 found = irr_rays[r];
            float cosine = max(dot(dir, irr_dirs[r]), 0.0);
            float w = cosine * irr_over[r];
            if (!(w > 0.0)) {
                continue;
            }
            bool sees_sky = found.w >= SKY_MISS_THRESHOLD;
            if (found.w < 0.0) {
                whole -= w;
            } else if (!sees_sky) {
                geom_sum += finite(max(found.rgb, 0.0)) * w;
            }
            // The even rays alone say how much of the sky shows, both sums by the same ones. So an open
            // sky shows whole in every update, and what a back face hides counts in neither.
            if (r < RAYS && found.w >= 0.0) {
                float sky = cosine * irr_sky[r];
                sky_whole += sky;
                sky_sum += sees_sky ? sky : 0.0;
            }
        }
        fresh = geom_sum / max(whole, 0.25 * PI);
        fresh_sky = sky_whole > 0.0 ? saturate(sky_sum / sky_whole) : 0.0;
        if (update.emitter_count > 0u) {
            float3 nee_sum = float3(0.0);
            for (uint i = 0u; i < NEE_RAYS; i++) {
                float w = max(dot(dir, irr_nee_dir[i]), 0.0);
                nee_sum += w * irr_nee_flux[i];
            }
            fresh += nee_sum / (PI * float(NEE_RAYS));
        }
        fresh = min(finite(max(fresh, 0.0)), BRIGHTEST);
        kept = fresh;
        kept_sky = fresh_sky;
        if (!reset_age) {
            float4 prev = storage[update.irradiance_storage][uint3(tile_origin + thread.xy, 0u)];
            if (all_finite4(prev)) {
                kept = decode_irradiance(prev.rgb);
                kept_sky = saturate(prev.a);
            }
        }
        found_here = float2(luminance(fresh), luminance(kept));
    }
    irr_found[local_idx] = found_here;
    GroupMemoryBarrierWithGroupSync();

    uint3 at = uint3(probe_texel(slot, probe_idx), 0u);
    float4 state = storage[update.states_storage][at];
    float count = state.w;
    float dark = RELIT_DARK / max(push.frame.exposure, 1e-6);
    uint moved = 0u;
    for (uint i = 0u; i < RAYS; i++) {
        moved += irr_moved[i];
    }
    float2 means = float2(0.0);
    for (uint i = 0u; i < IRRADIANCE_TILE * IRRADIANCE_TILE; i++) {
        means += irr_found[i] / float(IRRADIANCE_WAYS * IRRADIANCE_WAYS);
    }
    // Where new rays look, a probe whose light is far from what it held starts over. Only then, since
    // weighing what's found by what it is would bias the mean.
    if ((update.relit & (RELIT_LOOKS | RELIT_FOLLOWS)) == RELIT_LOOKS && age >= WARM_AGE) {
        if (abs(means.x - means.y) / max(max(means.x, means.y), dark) > RELIT) {
            age = 1.0;
            count = age + ANEW_SHOWS;
        }
    }
    bool shifted = (half_flags & HALF_FLAG_SHIFTED) != 0u
        || (moved >= REBUILT_RAYS && age >= WARM_AGE);
    if (shifted && local_idx == 0u) {
        uint others;
        InterlockedOr(((uint*)push.selected)[pair_idx * 4u + 3u],
                      5u << (SHARES_ANEW_SHIFT + half), others);
    }
    if (shifted && !again) {
        age = 1.0;
        count = ANEW_SHOWS;
    }

    uint3 record_at = uint3(record_texel(slot, probe_idx), 0u);
    uint3 lean_at = record_at + uint3(RECORD_APART, 0u);
    Record now = recorded(update.emitter_count > 0u);
    // What the last updates found on average, or 0 since it followed a change, and how far chance takes one
    // of them off that.
    uint3 recent_at = uint3(turns_texel(slot, pair_in_c) + uint2(half, 0u), 0u);
    float4 recent = storage[update.states_storage][recent_at];
    bool records = (update.relit & RELIT_WAITS) == 0u || age < WARM_AGE || reset_age;
    if (again) {
        float4 mean = storage[update.states_storage][record_at];
        float4 lean = storage[update.states_storage][lean_at];
        float2 light = float2(luminance(now.mean), luminance(mean.rgb));
        // Of what's there now, because light that's gone takes some rounds to stop bouncing: where it was
        // most of a probe's, what's left of it would outshine the rest.
        float changed =
            max(abs(light.x - light.y), length(now.lean - lean.xyz)) / max(light.x, dark);
        // A new wall far off hides the sky, though it's past what the distances tell apart.
        float sky = (update.relit & RELIT_REBUILT) != 0u ? now.sky - lean.w : 0.0;
        changed = max(changed, abs(sky) / max(now.sky, LEAST_SKY));
        if (local_idx == 0u && abs(sky) > SHARES_ANEW * max(now.sky, lean.w)) {
            uint others;
            InterlockedOr(((uint*)push.selected)[pair_idx * 4u + 3u],
                          1u << (SHARES_ANEW_SHIFT + half), others);
        }
        records = changed > LEAST_CHANGE || shifted;
        // What it holds from here on is what its last updates would find.
        recent.z = records ? 0.0 : recent.z;
        if (records && count > 0.0) {
            // Of what the rays say changed, updates since they were traced hold a part already, where a
            // look had to wait. And rays that found far more than the probe holds, as where one of them met
            // a small patch of sun, find that much too large a change.
            float since = max(state.w - 1.0 - mean.w, 0.0);
            float left = pow(1.0 - bounced_share(float(history_of(sel))), since)
                * min(2.0 * means.y / max(light.y, 1e-20), 1.0);
            float3 tint = (now.mean + mean.rgb) / max(light.x + light.y, 1e-20);
            float3 more = now.mean - mean.rgb
                + tint * (2.0 * dot(now.lean - lean.xyz, irradiance_way(thread.xy)));
            kept = max(kept + more * left, 0.0);
            kept_sky = saturate(kept_sky + sky);
            // One update's rays find the change with an error in proportion to it. So the more the light
            // changed, the fewer updates its mean counts as, and the nearer it goes to what this one found.
            // It stays warm, though: one that warms no longer follows, and would hold on to light that's
            // still leaving the room.
            float holds = max(means.y + (light.x - light.y) * left, 0.0);
            bool anew = shifted || changed >= ANEW
                || (age < LATELY && changed > STILL_CHANGES
                    && abs(means.x - holds) > LATELY_OFF * max(means.x, holds));
            float error = anew ? 1.0 : changed * changed;
            kept = lerp(kept, fresh, error);
            kept_sky = lerp(kept_sky, fresh_sky, error);
            float counts = shifted ? ANEW_SHOWS
                : anew ? 1.0 + ANEW_SHOWS
                : max(round(1.0 / (1.0 / age + error)), WARM_AGE);
            count = counts < age - 1.0 ? counts : count;
        }
    } else {
        float last = luminance(storage[update.states_storage][record_at].rgb);
        float apart = reset_age ? 0.0 : luminance(now.mean) - last;
        float newest = 1.0 / max(age, 1.0);
        recent.z = lerp(recent.z > 0.0 ? recent.z : means.y, means.x, max(newest, 1.0 / RECENT));
        recent.w = sqrt(lerp(recent.w * recent.w, 0.5 * apart * apart,
                             max(newest, 1.0 / NOISE_RECENT)));
        float brighter = max(max(recent.z, means.y), dark);
        float noise = recent.w / sqrt(2.0 * RECENT - 1.0);
        if (age >= NOISE_KNOWN
            && abs(recent.z - means.y) > max(SURELY * noise, DRIFTS * brighter)) {
            age = WARM_AGE;
            count = age;
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (local_idx == 0u && count != state.w) {
        storage[update.states_storage][at] = float4(state.xyz, count);
    }
    if (local_idx == 0u && records) {
        float turn = float(half_turn(sel, half));
        storage[update.states_storage][record_at] = float4(now.mean, turn);
        storage[update.states_storage][lean_at] = float4(now.lean, now.sky);
    }
    if (local_idx == 0u) {
        storage[update.states_storage][recent_at] =
            float4(recent.xy, dithered_half(float4(recent.zw, 0.0, 0.0), chances(at.xy, update.seed)).xy);
    }
    if (interior) {
        // Bounced light comes from what the probes held, so newer updates outweigh older ones. The
        // sky's visibility doesn't: its updates weigh the same, up to where the mean runs.
        float runs = bounced_share(float(history_of(sel)));
        float alpha = reset_age ? 1.0 : bounced_share(age);
        float sky_alpha = reset_age ? 1.0 : max(1.0 / max(age, 1.0), runs);
        if (again) {
            // `kept` has what changed.
            alpha = count > 0.0 ? 0.0 : 1.0;
            sky_alpha = alpha;
        }
        // Blended in linear light: the mean of square roots would lose light to noise.
        float3 light = min(finite(max(lerp(kept, fresh, alpha), 0.0)), BRIGHTEST);
        float4 blended = float4(encode_irradiance(light), lerp(kept_sky, fresh_sky, sky_alpha));
        irr_tile[thread.y][thread.x] =
            dithered_half(blended, chances(tile_origin + thread.xy, update.seed));
    }
    GroupMemoryBarrierWithGroupSync();

    // The spare row and column repeat the last, for a look-up that rounding takes past it.
    uint2 src = min(thread.xy, IRRADIANCE_WAYS - 1u);
    // Where nothing changed, the tile stays as it is.
    if (!again || records || count != state.w) {
        storage[update.irradiance_storage][uint3(tile_origin + thread.xy, 0u)] =
            irr_tile[src.y][src.x];
    }
}

// Shared tile and preloaded ray distances for `distances_main`.
groupshared float3 dist_dirs[2][RAYS];
groupshared float dist_near[2][RAYS];
// 1 for a ray that found the sky, 0 for one that found something, and -1 for one that found a back face.
groupshared float dist_sky[2][RAYS];
groupshared float4 dist_tile[DISTANCES_TILE][DISTANCES_TILE];

// The mean of `d^DISTANCE_POWER` over a sphere's ways: what a ray weighs in a texel on average.
static const float DISTANCE_SHARE = 0.5 / (DISTANCE_POWER + 1.0);

// The cosine's exponent of the lobe round a way that a texel of the sky's shares holds, about as wide as
// its texels stand apart, and what a ray weighs in one on average. In a model of Sponza's courts, half as
// wide or half as many texels a side strays further from rays along lobes.
static const float SHARE_POWER = 32.0;
static const float SHARE_SHARE = 0.5 / (SHARE_POWER + 1.0);

// `x` to the power of `SHARE_POWER`.
float2 share_weight(float2 x) {
    float2 y = x * x;
    y *= y;
    y *= y;
    y *= y;
    return y * y;
}

// Integrates the moments of how near rays end, `nearness_of` (even probe RG, odd probe BA), for one
// selected pair (`16x16` tile with 1-texel octahedral border), avoiding write-write races.
//
// An update counts in a texel's mean by how much its rays weigh there, because a narrow lobe holds
// a ray or none of each update's. So the mean is that of all rays of all updates.
//
// Its first `SHARES_SIDE` squared threads do so with the shares of the sky too (`sky_share`).
[shader("compute")]
[numthreads(DISTANCES_TILE, DISTANCES_TILE, 1)]
void distances_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint pair_idx = group.x;
    if (pair_idx >= push.control[0].x) {
        return;
    }
    uint4 sel = push.selected[pair_idx];
    uint2 flags = uint2(sel.y & 0xFFFFu, sel.y >> 16u);
    // Rays traced again say nothing new, except of the sky, where what came or went hid it from them.
    bool2 active = (flags & (HALF_FLAG_ACTIVE | HALF_FLAG_FOLLOWS)) == HALF_FLAG_ACTIVE;
    bool2 anew = (sel.w & (uint2(1u, 2u) << SHARES_ANEW_SHIFT)) != 0u;
    // Nor of how far things are, unless what came or went moved them.
    bool2 shifted = (sel.w & (uint2(1u, 2u) << DISTANCES_ANEW_SHIFT)) != 0u;
    if (!any(active) && !any(anew) && !any(shifted)) {
        return;
    }

    ProbeUpdate update = *push.update;
    uint cascade = sel.x >> 16u;
    uint pair_in_c = sel.x & 0xFFFFu;
    uint slot = update.wraps[cascade].w;
    float inv_spacing = 1.0 / max(update.corners[cascade].w, 1e-6);

    uint local_idx = thread.y * DISTANCES_TILE + thread.x;
    if (local_idx < RAYS) {
        for (uint half = 0u; half < 2u; half++) {
            dist_dirs[half][local_idx] =
                ray_way(probe_place(slot, pair_in_c * 2u + half), half_turn(sel, half), local_idx);
            float reach = push.rays[(pair_idx * 2u + half) * ALL_RAYS + local_idx].w;
            dist_near[half][local_idx] = nearness_of(reach_cells(reach, inv_spacing));
            dist_sky[half][local_idx] =
                reach < 0.0 ? -1.0 : (reach >= SKY_MISS_THRESHOLD ? 1.0 : 0.0);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 tile_origin = pair_tile(slot, pair_in_c * 2u) * DISTANCES_TILE;
    bool interior = thread.x >= 1u && thread.x <= DISTANCES_SIDE
                 && thread.y >= 1u && thread.y <= DISTANCES_SIDE;
    if (interior) {
        float4 pair = storage[update.distances_storage][uint3(tile_origin + thread.xy, 0u)];
        float3 dir = texel_way(thread.xy, DISTANCES_SIDE);
        for (uint half = 0u; half < 2u; half++) {
            if (!active[half] && !shifted[half]) {
                continue;
            }
            float2 sum = float2(0.0);
            float w_sum = 0.0;
            for (uint r = 0u; r < RAYS; r++) {
                float w = pow(max(dot(dir, dist_dirs[half][r]), 0.0), DISTANCE_POWER);
                float nearness = dist_near[half][r];
                sum += float2(nearness, nearness * nearness) * w;
                w_sum += w;
            }
            float farthest = nearness_of(MOST_NORM);
            float2 fresh = w_sum > 1e-12 ? sum / w_sum : float2(farthest, farthest * farthest);
            float2 kept = half == 0u ? pair.rg : pair.ba;
            float alpha = 1.0;
            if (!shifted[half] && (flags[half] & HALF_FLAG_RESET_AGE) == 0u && all_finite2(kept)) {
                float age = float(max((flags[half] >> HALF_AGE_SHIFT) & HALF_AGE_MASK, 1u));
                float runs = bounced_share(float(history_of(sel)));
                float share = w_sum / (float(RAYS) * DISTANCE_SHARE);
                alpha = saturate(max(1.0 / age, runs) * share);
            }
            float2 mean = lerp(kept, fresh, alpha);
            if (half == 0u) {
                pair.rg = mean;
            } else {
                pair.ba = mean;
            }
        }
        dist_tile[thread.y][thread.x] =
            dithered_half(pair, chances(tile_origin + thread.xy, update.seed));
    }
    if (all(thread.xy < SHARES_SIDE)) {
        uint2 texel = pair_tile(slot, pair_in_c * 2u) * SHARES_SIDE + thread.xy;
        float4 pair = shares[push.shares][uint3(texel, 0u)];
        float3 up = share_way(thread.xy);
        for (uint half = 0u; half < 2u; half++) {
            if (!active[half] && !anew[half]) {
                continue;
            }
            // The ways up and down.
            float2 sum = float2(0.0);
            float2 whole = float2(0.0);
            for (uint r = 0u; r < RAYS; r++) {
                float3 way = dist_dirs[half][r];
                float level = dot(up.xz, way.xz);
                float rise = up.y * way.y;
                float2 w = share_weight(max(float2(level + rise, level - rise), 0.0));
                float sky = dist_sky[half][r];
                w *= sky < 0.0 ? 0.0 : 1.0;
                sum += w * sky;
                whole += w;
            }
            float2 fresh = sum / max(whole, 1e-12);
            float2 kept = half == 0u ? pair.rg : pair.ba;
            float2 alpha = float2(1.0);
            if (!anew[half] && (flags[half] & HALF_FLAG_RESET_AGE) == 0u) {
                float age = float(max((flags[half] >> HALF_AGE_SHIFT) & HALF_AGE_MASK, 1u));
                float runs = bounced_share(float(history_of(sel)));
                alpha = saturate(max(1.0 / age, runs) * whole / (float(RAYS) * SHARE_SHARE));
            }
            float2 mean = lerp(kept, fresh, alpha);
            if (half == 0u) {
                pair.rg = mean;
            } else {
                pair.ba = mean;
            }
        }
        // One of the two bytes round it by chance, so that a small step isn't lost, and a quarter past
        // it, so that a store that rounds down keeps it.
        float4 bytes = floor(saturate(pair) * 255.0 + chances(texel, update.seed));
        shares[push.shares][uint3(texel, 0u)] = (min(bytes, 255.0) + 0.25) / 255.25;
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 src = repeated(thread.xy, DISTANCES_SIDE);
    storage[update.distances_storage][uint3(tile_origin + thread.xy, 0u)] = dist_tile[src.y][src.x];
}
