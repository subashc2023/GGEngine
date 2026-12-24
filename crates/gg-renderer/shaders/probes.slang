// Bounce light's probe atlas management passes: atlas clear, toroidal cell reset, deterministic
// priority scheduling, probe state/offset update, irradiance integration, and moment integration.
// bounce.slang defines the shared atlas layout and structs; trace.slang's `probes_main` traces
// the primary and emitter NEE rays between `schedule_main` and `states_main`.
//
// Pass order each frame:
// 1. `clear_main` (first frame / full reset): zeroes irradiance, distances and states atlases.
// 2. `entering_main` (when `cascade_mask != 0`): resets newly wrapped or reset cells in states.
// 3. `schedule_main` (1 workgroup, deterministic, zero compaction atomics): fills `selected`
//    (Tier 0 entering probes coarsest-first, then warming ones, then Tier 1 round-robin active +
//    recheck) and `control[0]`.
//    Then `ways_main` draws the ways of each selected probe's rays aimed round the lamps.
// 4. `probes_main` (in trace.slang): traces 64 rays spread evenly, 16 aimed ones and 16 NEE rays.
// 5. `states_main` (runs BEFORE irradiance & distances): stabilizes probe offsets and open-air
//    hysteresis, writes updated states, and packs `(active, reset_age, age)` into `selected.y`.
// 6. `irradiance_main` & `distances_main`: skip OFF probes completely, integrate interior texels
//    into linear-space running means + sqrt storage encoding / cell-normalized moments, and mirror
//    1-texel octahedral borders. While the lights or the meshes change, `irradiance_main` finds the
//    probes that must warm anew.

#include "shading.slang"

[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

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
static const float NEAREST_THING = 0.15;
// The least a probe moves for that.
static const float LEAST_MOVE = 0.05;
// The updates in which a probe takes its place, so that settled ones never jitter
// on rotated rays (backface inside-geometry culling remains active at all ages).
static const float RELOCATE_MAX_AGE = 4.0;
// How far updates 2 to 5 of a probe step from what it held toward the light they find: the Chebyshev
// iteration's steps, the inverses of its polynomial's roots on [1 - 0.7, 1 + 0.35].
//
// - Light bounces on by a share from 0.7 of itself, where white surfaces surround it, to -0.35, where
//   it goes back and forth between a floor and a ceiling. Whatever its share between, four steps
//   leave 3% of it to find, and 10% at 0.75, where replacing what was held leaves 0.75^4, 32%.
// - In this order the light hardly overshoots on its way, which would flash after a cut, and the
//   longest step's noise is smoothed by the next, whose rays find the light of many probes.
static const float4 BOUNCE_STEPS = float4(0.975, 1.603, 2.942, 0.763);
// The last of them.
static const float STEPPED = 5.0;
// The updates that what a probe holds once warm counts for. Its light shows by then, so an update
// moves it by a sixteenth at most.
static const float WARM_COUNTS = 16.0;
// How steeply an update then outweighs those before it: update `n` weighs as n^(NEWER - 1). So the
// mean forgets what it held before its neighbors' light had all arrived, and still converges.
static const float NEWER = 2.5;

// What update `age` takes of a probe's running mean of bounced light.
float bounced_share(float age) {
    if (age <= STEPPED) {
        return age < 2.0 ? 1.0 : BOUNCE_STEPS[uint(age + 0.5) - 2u];
    }
    // The rest of the warm ones weigh the same as the last step.
    return age <= WARM_AGE ? 1.0 / (age - STEPPED + 1.0)
                           : 1.0 / (WARM_COUNTS + (age - WARM_AGE) / NEWER);
}

// While the lights or the meshes change (`ProbeUpdate::relit`), the share a probe's light must be off by for
// it to warm anew, from the light found.
//
// Those that do wait until every probe has been looked at (`RELIT_WARM`), and then warm in step, as
// after a cut: a lamp's light has to bounce between all the probes of a room.
static const float RELIT = 0.2;
// Where meshes came or went, the rays that must reach elsewhere than a probe's distances say, by this
// many cells and twice their spread, for it to start from nothing: it sees through what's new.
static const uint REBUILT_RAYS = 6u;
static const float REBUILT_REACH = 0.3;
// The light, as the exposure shows it, below which a probe's is as good as dark, and mostly noise.
static const float RELIT_DARK = 0.005;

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

// Zeroes irradiance (`768x2304`), distances (`768x4608`) and states (`96x288`) in one dispatch.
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
    if (p.x < PROBE_COLUMNS && p.y < PROBE_ROWS * PROBE_CASCADES) {
        storage[update.states_storage][uint3(p, 0u)] = float4(0.0);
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
}

// Prefix-sum scratch for `schedule_main`:
// `scan_a`: each cascade's tier-0 pairs, the coarsest's first
// `scan_b`: (tier1_after_cursor, tier1_before_cursor, warming_after_cursor, warming_before_cursor)
// `scan_c`: active_probes
groupshared uint4 scan_a[SCHED_THREADS];
groupshared uint4 scan_b[SCHED_THREADS];
groupshared uint scan_c[SCHED_THREADS];

// Deterministically selects up to `pair_budget` pairs with zero compaction atomics.
// Tier 0 (state.w == 0) is ordered coarsest cascade first;
// Tier 0.5 (0 < state.w < WARM_AGE) finishes initial warming before steady-state updates, from
// `update.cursor` on too, so that probes warm in step: each takes its neighbors' light as it grows;
// While probes look for new light, all that do are tier 1, and none warms;
// Tier 1 resumes round-robin from `update.cursor` for settled active probes and periodic rechecks.
[shader("compute")]
[numthreads(SCHED_THREADS, 1, 1)]
void schedule_main(uint3 local: SV_GroupThreadID) {
    ProbeUpdate update = *push.update;
    uint t = local.x;
    uint first = min(t * PAIRS_PER_THREAD, TOTAL_PROBE_PAIRS);
    uint last = min(first + PAIRS_PER_THREAD, TOTAL_PROBE_PAIRS);
    bool finds = update.relit == RELIT_FIND || update.relit == RELIT_REBUILT;
    uint cursor = finds ? 0u : update.cursor % TOTAL_PROBE_PAIRS;
    uint recheck_phase = update.recheck_phase & 7u;
    Texture2D states = textures[update.states_sampled];

    uint t0_lo = 0u;
    uint t0_hi = 0u;
    uint tw_lo = 0u;
    uint tw_hi = 0u;
    uint t1_lo = 0u;
    uint t1_hi = 0u;
    uint4 cnt_t0 = uint4(0u);
    uint cnt_warm_after = 0u;
    uint cnt_warm_before = 0u;
    uint cnt_t1_after = 0u;
    uint cnt_t1_before = 0u;
    uint cnt_active = 0u;

    for (uint g = first; g < last; g++) {
        uint c = g / PROBE_PAIRS;
        if (!(update.corners[c].w > 0.0)) {
            continue;
        }
        uint pair_in_c = g - c * PROBE_PAIRS;
        uint slot = update.wraps[c].w;
        float4 st0 = states.Load(int3(probe_texel(slot, pair_in_c * 2u), 0));
        float4 st1 = states.Load(int3(probe_texel(slot, pair_in_c * 2u + 1u), 0));
        float s0 = all_finite4(st0) ? st0.w : 0.0;
        float s1 = all_finite4(st1) ? st1.w : 0.0;

        if (s0 > 0.0) {
            cnt_active++;
        }
        if (s1 > 0.0) {
            cnt_active++;
        }

        // Those that start from nothing while others look for new light wait for them.
        bool enters = (s0 == 0.0) || (s1 == 0.0);
        bool is_t0 = enters && !finds;
        bool needs_warm = !enters && ((s0 > 0.0 && s0 < WARM_AGE) || (s1 > 0.0 && s1 < WARM_AGE));
        // During the cold-start Tier-0 sweep (`bouncing == 0`), hold warming updates until
        // multi-bounce turns on so probes spend their 7 warming passes converging multi-bounce,
        // while still counting `needs_warm` in `unsettled_pairs` so settling never clears early.
        bool is_warm = (update.bouncing != 0u) && needs_warm;
        bool recheck = (g & 7u) == recheck_phase;
        bool p0_t1 = (update.bouncing != 0u) && ((s0 >= WARM_AGE) || (s0 < 0.0 && recheck));
        bool p1_t1 = (update.bouncing != 0u) && ((s1 >= WARM_AGE) || (s1 < 0.0 && recheck));
        bool is_t1 = !is_t0 && (finds ? update.relit == RELIT_REBUILT || s0 > 0.0 || s1 > 0.0
                                      : !needs_warm && (p0_t1 || p1_t1));

        uint bit = g - first;
        if (is_t0) {
            if (bit < 32u) {
                t0_lo |= (1u << bit);
            } else {
                t0_hi |= (1u << (bit - 32u));
            }
            cnt_t0[PROBE_CASCADES - 1u - c]++;
        } else if (needs_warm && !finds) {
            if (is_warm) {
                if (bit < 32u) {
                    tw_lo |= (1u << bit);
                } else {
                    tw_hi |= (1u << (bit - 32u));
                }
            }
            if (g >= cursor) {
                cnt_warm_after++;
            } else {
                cnt_warm_before++;
            }
        } else if (is_t1) {
            // Counted, to say how many are unsettled.
            cnt_warm_before += needs_warm ? 1u : 0u;
            if (bit < 32u) {
                t1_lo |= (1u << bit);
            } else {
                t1_hi |= (1u << (bit - 32u));
            }
            if (g >= cursor) {
                cnt_t1_after++;
            } else {
                cnt_t1_before++;
            }
        }
    }

    scan_a[t] = cnt_t0;
    scan_b[t] = uint4(cnt_t1_after, cnt_t1_before, cnt_warm_after, cnt_warm_before);
    scan_c[t] = cnt_active;
    for (uint apart = 1u; apart < SCHED_THREADS; apart <<= 1u) {
        GroupMemoryBarrierWithGroupSync();
        uint4 prev_a = t >= apart ? scan_a[t - apart] : uint4(0u);
        uint4 prev_b = t >= apart ? scan_b[t - apart] : uint4(0u);
        uint prev_c = t >= apart ? scan_c[t - apart] : 0u;
        GroupMemoryBarrierWithGroupSync();
        scan_a[t] += prev_a;
        scan_b[t] += prev_b;
        scan_c[t] += prev_c;
    }
    GroupMemoryBarrierWithGroupSync();

    uint4 tot_a = scan_a[SCHED_THREADS - 1u];
    uint4 tot_b = scan_b[SCHED_THREADS - 1u];
    uint4 excl_a = t > 0u ? scan_a[t - 1u] : uint4(0u);
    uint4 excl_b = t > 0u ? scan_b[t - 1u] : uint4(0u);

    uint4 off_t0 = uint4(0u, tot_a.x, tot_a.x + tot_a.y, tot_a.x + tot_a.y + tot_a.z) + excl_a;
    uint base_warm = tot_a.x + tot_a.y + tot_a.z + tot_a.w;
    // While the lights change, a third of the budget is the settled ones', as far as there are, or
    // probes that keep warming anew, as round a lamp that flickers, would leave them none.
    uint settled = tot_b.x + tot_b.y;
    uint kept = update.relit != 0u ? min(settled, update.pair_budget / 3u) : 0u;
    uint free = max(update.pair_budget - kept, base_warm) - base_warm;
    uint scheduled_warm = update.bouncing != 0u && !finds ? min(tot_b.z + tot_b.w, free) : 0u;
    uint base_t1_after = base_warm + scheduled_warm;
    uint base_t1_before = base_t1_after + tot_b.x;
    // Looking for new light, frames share the pairs out in order: `update.cursor` of them looked.
    uint seen = finds ? min(update.cursor, settled) : 0u;
    uint total_candidates = base_t1_before + tot_b.y - seen;
    // Beside entering and warming probes, settled ones take what's kept for them, and else what's
    // steady.
    uint most = max(base_t1_after + kept, update.steady_budget);
    uint selected_pairs = min(total_candidates, min(most, update.pair_budget));
    uint entering_pairs = base_warm;
    uint unsettled_pairs = entering_pairs + tot_b.z + tot_b.w;

    uint off_warm_after = base_warm + excl_b.z;
    uint off_warm_before = base_warm + tot_b.z + excl_b.w;
    uint off_t1_after = base_t1_after + excl_b.x;
    uint off_t1_before = base_t1_before + excl_b.y;

    for (uint g = first; g < last; g++) {
        uint bit = g - first;
        bool is_t0 = bit < 32u ? ((t0_lo & (1u << bit)) != 0u) : ((t0_hi & (1u << (bit - 32u))) != 0u);
        bool is_warm = bit < 32u ? ((tw_lo & (1u << bit)) != 0u) : ((tw_hi & (1u << (bit - 32u))) != 0u);
        bool is_t1 = bit < 32u ? ((t1_lo & (1u << bit)) != 0u) : ((t1_hi & (1u << (bit - 32u))) != 0u);
        if (!is_t0 && !is_warm && !is_t1) {
            continue;
        }
        uint c = g / PROBE_PAIRS;
        uint pair_in_c = g - c * PROBE_PAIRS;
        uint dst;
        if (is_t0) {
            dst = off_t0[PROBE_CASCADES - 1u - c]++;
        } else if (is_warm) {
            dst = (g >= cursor) ? off_warm_after++ : off_warm_before++;
            if (dst >= base_t1_after) {
                continue;
            }
        } else {
            dst = (g >= cursor) ? off_t1_after++ : off_t1_before++;
            if (dst < base_t1_after + seen) {
                continue;
            }
            dst -= seen;
        }
        if (dst < selected_pairs) {
            uint slot = update.wraps[c].w;
            float4 st0 = states.Load(int3(probe_texel(slot, pair_in_c * 2u), 0));
            float4 st1 = states.Load(int3(probe_texel(slot, pair_in_c * 2u + 1u), 0));
            uint turns = turn_of(update, all_finite4(st0) ? st0.w : 0.0)
                       | (turn_of(update, all_finite4(st1) ? st1.w : 0.0) << 16u);
            push.selected[dst] = uint4((c << 16u) | pair_in_c, 0u, turns, 0u);
        }
    }

    // Write `control[0]` unconditionally from the return block across all lanes so AMD's driver
    // (25.10.30.02) never drops the pushed pointer behind `if (t == 0)` (exposure.slang). Every
    // thread targeting a lane writes the exact same deterministic value.
    uint lane = t & 3u;
    uint word = select(lane == 0u, selected_pairs,
                select(lane == 1u, unsettled_pairs,
                select(lane == 2u, scan_c[SCHED_THREADS - 1u], entering_pairs)));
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
// Walls near the probe: the way to each, and how far it is, by the nearest ray that hits it.
groupshared float4 st_wall;
groupshared uint st_on_wall[RAYS];
groupshared float st_off_wall[RAYS];
groupshared uint st_off_wall_ray[RAYS];

// Whether ray `way`, of reach `reach`, hits the wall at `wall`, a way and how far it is, to within a
// tenth of `spacing`.
bool on_wall(float4 wall, float3 way, float reach, float spacing) {
    float toward = dot(way, wall.xyz);
    return toward > 0.2 && abs(toward * reach - wall.w) < 0.1 * spacing;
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

    for (uint half = 0u; half < 2u; half++) {
        uint probe_idx = pair_in_c * 2u + half;
        uint2 probe_xy = probe_texel(slot, probe_idx);
        uint place = probe_place(slot, probe_idx);
        uint turn = half_turn(selected, half);
        float3 rdir = ray_way(place, turn, r);
        if (r == 0u) {
            float4 loaded = storage[update.states_storage][uint3(probe_xy, 0u)];
            st_prev = all_finite4(loaded) ? loaded : float4(0.0);
        }
        GroupMemoryBarrierWithGroupSync();

        float3 offset = st_prev.xyz;
        float off_len = length(offset);

        float reach = push.rays[(pair_idx * 2u + half) * ALL_RAYS + r].w;
        bool is_back = reach < 0.0;
        bool is_sky = reach >= SKY_MISS_THRESHOLD;
        bool is_front = reach >= 0.0 && !is_sky;

        st_backs[r] = is_back ? 1u : 0u;
        st_min_front[r] = is_front ? reach : FARTHEST;
        st_min_front_ray[r] = r;
        st_min_back[r] = is_back ? (-reach) : FARTHEST;
        st_min_back_ray[r] = r;
        st_far_front[r] = is_front ? reach : (is_sky ? (MOST_NORM * spacing) : 0.0);
        st_far_front_ray[r] = r;

        for (uint apart = RAYS / 2u; apart > 0u; apart >>= 1u) {
            GroupMemoryBarrierWithGroupSync();
            if (r < apart) {
                uint o = r + apart;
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
        for (uint i = 0u; i < 2u; i++) {
            if (r == 0u) {
                uint nearest = i == 0u ? st_min_front_ray[0] : st_off_wall_ray[0];
                float dist = i == 0u ? st_min_front[0] : st_off_wall[0];
                st_wall = float4(ray_way(place, turn, nearest), dist);
            }
            GroupMemoryBarrierWithGroupSync();
            walls[i] = st_wall;
            bool on = is_front && on_wall(walls[i], rdir, reach, spacing);
            st_on_wall[r] = on ? 1u : 0u;
            bool off = is_front && !on && dot(rdir, walls[i].xyz) < 0.5;
            st_off_wall[r] = off ? reach : FARTHEST;
            st_off_wall_ray[r] = r;
            for (uint apart = RAYS / 2u; apart > 0u; apart >>= 1u) {
                GroupMemoryBarrierWithGroupSync();
                if (r < apart) {
                    uint o = r + apart;
                    st_on_wall[r] += st_on_wall[o];
                    if (st_off_wall[o] < st_off_wall[r]) {
                        st_off_wall[r] = st_off_wall[o];
                        st_off_wall_ray[r] = st_off_wall_ray[o];
                    }
                }
            }
            GroupMemoryBarrierWithGroupSync();
            hits[i] = st_on_wall[0];
        }
        GroupMemoryBarrierWithGroupSync();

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
                    for (uint i = 0u; i < 2u; i++) {
                        float away = walls[i].w / spacing;
                        if (hits[i] >= WALL_RAYS && away < WALL_REACH) {
                            cand += walls[i].xyz * (away - WALL_STAND);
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
                        // Advance age monotonically so relocation never restarts warming or stalls
                        // settling; when relocated, skip this frame's texel write so `prev_offset`
                        // rays do not overwrite valid texels before next frame traces `new_offset`.
                        active = !relocated;
                        reset_age = false;
                        next_state = min(floor(prev_state) + 1.0, float(update.history));
                    }
                }
            }

            storage[update.states_storage][uint3(probe_xy, 0u)] = float4(new_offset, next_state);
            uint age_u = active ? clamp(uint(next_state + 0.5), 1u, MOST_HISTORY) : 1u;
            uint half_flags = (active ? HALF_FLAG_ACTIVE : 0u)
                            | (reset_age ? HALF_FLAG_RESET_AGE : 0u)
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
    }
}

// How far a ray of `reach` (`probe_light`) reaches in cells, `inv_spacing` a unit, at most
// `MOST_NORM`. A back face counts as nearer than it is, so what's behind it stays hidden.
float reach_cells(float reach, float inv_spacing) {
    float cells = reach >= SKY_MISS_THRESHOLD ? MOST_NORM
        : (reach < 0.0 ? -0.2 * reach : reach) * inv_spacing;
    return min(cells, MOST_NORM);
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

// How rough the sky's cube is read along a ray, so that no small bright cloud is hit or missed by
// chance: about as wide as the rays stand apart.
static const float SKY_ROUGHNESS = 0.2;
// The updates a guide remembers at most: what's small and bright, few updates find.
static const float GUIDE_HISTORY = 64.0;

// Integrates geometry-only irradiance (sqrt-encoded RGB) and sky visibility (A) for one selected
// probe (`8x8` tile with 1-texel octahedral border), skipping OFF probes.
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
    if (update.relit == RELIT_REBUILT) {
        float2 uv = tile_uv(pair_tile(slot, probe_idx), DISTANCES_SIDE, irr_dirs[local_idx],
                            DISTANCES_SIZE);
        float4 both =
            textures[update.distances_sampled].SampleLevel(samplers[LINEAR_CLAMP], uv, 0.0);
        float2 moments = half == 0u ? both.rg : both.ba;
        float spread = sqrt(max(moments.y - moments.x * moments.x, 0.0));
        float reach = reach_cells(irr_rays[local_idx].w, 1.0 / max(update.corners[cascade].w, 1e-6));
        irr_moved[local_idx] =
            abs(reach - moments.x) > max(2.0 * spread, REBUILT_REACH) ? 1u : 0u;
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
    bool interior = thread.x >= 1u && thread.x <= IRRADIANCE_SIDE
                 && thread.y >= 1u && thread.y <= IRRADIANCE_SIDE;
    float3 fresh = float3(0.0);
    float fresh_sky = 0.0;
    float3 kept = float3(0.0);
    float kept_sky = 0.0;
    float2 found_here = float2(0.0);
    if (interior) {
        float3 dir = texel_way(thread.xy, IRRADIANCE_SIDE);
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

    // While the lights change, a probe whose light is far from what it held starts over. Only then,
    // since weighing what's found by what it is would bias the mean.
    if (update.relit != 0u && update.relit != RELIT_WARM && age >= WARM_AGE) {
        float2 sums = float2(0.0);
        for (uint i = 0u; i < IRRADIANCE_TILE * IRRADIANCE_TILE; i++) {
            sums += irr_found[i];
        }
        float dark = float(IRRADIANCE_SIDE * IRRADIANCE_SIDE) * RELIT_DARK
            / max(update.base_exposure, 1e-6);
        float off = abs(sums.x - sums.y) / max(max(sums.x, sums.y), dark);
        uint moved = 0u;
        for (uint i = 0u; i < RAYS; i++) {
            moved += irr_moved[i];
        }
        if (moved >= REBUILT_RAYS || off > RELIT) {
            age = moved >= REBUILT_RAYS ? 0.0 : 1.0;
            if (local_idx == 0u) {
                uint3 at = uint3(probe_texel(slot, probe_idx), 0u);
                float4 state = storage[update.states_storage][at];
                storage[update.states_storage][at] = float4(state.xyz, age);
            }
        }
    }
    if (interior) {
        // Bounced light comes from what the probes held, so newer updates outweigh older ones. The
        // sky's visibility doesn't: its updates weigh the same, up to where the mean runs.
        float runs = bounced_share(float(update.history));
        float alpha = reset_age ? 1.0 : bounced_share(age);
        float sky_alpha = reset_age ? 1.0 : max(1.0 / max(age, 1.0), runs);
        // Blended in linear light: the mean of square roots would lose light to noise.
        float3 light = min(finite(max(lerp(kept, fresh, alpha), 0.0)), BRIGHTEST);
        float4 blended = float4(encode_irradiance(light), lerp(kept_sky, fresh_sky, sky_alpha));
        irr_tile[thread.y][thread.x] =
            dithered_half(blended, chances(tile_origin + thread.xy, update.seed));
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 src = repeated(thread.xy, IRRADIANCE_SIDE);
    storage[update.irradiance_storage][uint3(tile_origin + thread.xy, 0u)] = irr_tile[src.y][src.x];
}

// Shared tile and preloaded ray distances for `distances_main`.
groupshared float3 dist_dirs[2][RAYS];
groupshared float dist_reach[2][RAYS];
groupshared float4 dist_tile[DISTANCES_TILE][DISTANCES_TILE];

// The mean of `d^DISTANCE_POWER` over a sphere's ways: what a ray weighs in a texel on average.
static const float DISTANCE_SHARE = 0.5 / (DISTANCE_POWER + 1.0);

// Integrates cell-normalized radial distance moments (even probe RG, odd probe BA) for one
// selected pair (`16x16` tile with 1-texel octahedral border), avoiding write-write races.
//
// An update counts in a texel's mean by how much its rays weigh there, because a narrow lobe holds
// a ray or none of each update's. So the mean is that of all rays of all updates.
[shader("compute")]
[numthreads(DISTANCES_TILE, DISTANCES_TILE, 1)]
void distances_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint pair_idx = group.x;
    if (pair_idx >= push.control[0].x) {
        return;
    }
    uint4 sel = push.selected[pair_idx];
    uint2 flags = uint2(sel.y & 0xFFFFu, sel.y >> 16u);
    bool2 active = (flags & HALF_FLAG_ACTIVE) != 0u;
    if (!any(active)) {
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
            dist_reach[half][local_idx] =
                reach_cells(push.rays[(pair_idx * 2u + half) * ALL_RAYS + local_idx].w, inv_spacing);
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
            if (!active[half]) {
                continue;
            }
            float2 sum = float2(0.0);
            float w_sum = 0.0;
            for (uint r = 0u; r < RAYS; r++) {
                float w = pow(max(dot(dir, dist_dirs[half][r]), 0.0), DISTANCE_POWER);
                float cells = dist_reach[half][r];
                sum += float2(cells, cells * cells) * w;
                w_sum += w;
            }
            float2 fresh = w_sum > 1e-12 ? sum / w_sum : float2(MOST_NORM, MOST_NORM * MOST_NORM);
            float2 kept = half == 0u ? pair.rg : pair.ba;
            float alpha = 1.0;
            if ((flags[half] & HALF_FLAG_RESET_AGE) == 0u && all_finite2(kept)) {
                float age = float(max((flags[half] >> HALF_AGE_SHIFT) & HALF_AGE_MASK, 1u));
                float runs = bounced_share(float(update.history));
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
    GroupMemoryBarrierWithGroupSync();

    uint2 src = repeated(thread.xy, DISTANCES_SIDE);
    storage[update.distances_storage][uint3(tile_origin + thread.xy, 0u)] = dist_tile[src.y][src.x];
}
