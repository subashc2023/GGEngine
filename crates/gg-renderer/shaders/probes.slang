// Bounce light's probe atlas management passes: atlas clear, toroidal cell reset, deterministic
// priority scheduling, probe state/offset update, irradiance integration, and moment integration.
// bounce.slang defines the shared atlas layout and structs; trace.slang's `probes_main` traces
// the primary and emitter NEE rays between `schedule_main` and `states_main`.
//
// Pass order each frame:
// 1. `clear_main` (first frame / full reset): zeroes irradiance, distances and states atlases.
// 2. `entering_main` (when `cascade_mask != 0`): resets newly wrapped or reset cells in states.
// 3. `schedule_main` (1 workgroup, deterministic, zero compaction atomics): fills `selected`
//    (Tier 0 entering probes coarsest-first, then Tier 1 round-robin active + recheck) and
//    `control[0]`.
// 4. `probes_main` (in trace.slang): traces 64 primary rays + 16 NEE rays.
// 5. `states_main` (runs BEFORE irradiance & distances): stabilizes probe offsets and open-air
//    hysteresis, writes updated states, and packs `(active, reset_age, age)` into `selected.y`.
// 6. `irradiance_main` & `distances_main`: skip OFF probes completely, integrate interior texels
//    with linear-space EMA + sqrt storage encoding / cell-normalized moments, and mirror 1-texel
//    octahedral borders.

#include "shading.slang"

[[vk::binding(2, 0)]] [format("rgba16f")] RWTexture2DArray<float4> storage[];

[[vk::push_constant]] ConstantBuffer<ProbesPush> push;

// Maximum offset from cell center in cell units, distance cosine exponent, and relocation cutoff.
static const float MAX_OFFSET = 0.45;
static const float DISTANCE_POWER = 16.0;
static const uint MAX_AGE = 64u;
// Freeze near-wall push/pull nudging after initial placement so settled probes never jitter offsets
// on rotated rays (backface inside-geometry culling remains active at all ages).
static const float RELOCATE_MAX_AGE = 4.0;
// Maximum upward step per update in sqrt-encoded irradiance for settled probes, preventing
// single-frame NEE/Monte Carlo fireflies from spiking probes while letting real lights fade in.
static const float MAX_BRIGHTEN_STEP = 0.025;

// Scheduler workgroup width and contiguous pairs scanned per thread.
static const uint SCHED_THREADS = 256u;
static const uint PAIRS_PER_THREAD = (TOTAL_PROBE_PAIRS + SCHED_THREADS - 1u) / SCHED_THREADS;

// Half-float round-to-nearest for non-negative values in [0, BRIGHTEST].
float4 nearest_half(float4 x) {
    float4 c = clamp(x, 0.0, BRIGHTEST);
    uint4 kept = (asuint(c) + 0x1000u) & ~0x1FFFu;
    return select(c < 6.103515625e-5, round(c * 16777216.0) / 16777216.0, asfloat(kept));
}

// Bitwise finiteness checks immune to driver fast-math folding.
bool all_finite4(float4 v) {
    return all((asuint(v) & 0x7F800000u) != 0x7F800000u);
}

bool all_finite2(float2 v) {
    return all((asuint(v) & 0x7F800000u) != 0x7F800000u);
}

// Zeroes irradiance (`768x1728`), distances (`768x3456`) and states (`96x216`) in one dispatch.
[shader("compute")]
[numthreads(8, 8, 1)]
void clear_main(uint3 id: SV_DispatchThreadID) {
    ProbeUpdate update = *push.update;
    uint2 p = id.xy;
    if (p.x < PAIR_COLUMNS * DISTANCES_TILE && p.y < PROBE_ROWS * PROBE_CASCADES * DISTANCES_TILE) {
        storage[update.distances_storage][uint3(p, 0u)] = float4(0.0);
    }
    if (p.x < PROBE_COLUMNS * IRRADIANCE_TILE
        && p.y < PROBE_ROWS * PROBE_CASCADES * IRRADIANCE_TILE) {
        storage[update.irradiance_storage][uint3(p, 0u)] = float4(0.0);
    }
    if (p.x < PROBE_COLUMNS && p.y < PROBE_ROWS * PROBE_CASCADES) {
        storage[update.states_storage][uint3(p, 0u)] = float4(0.0);
    }
}

// Resets newly wrapped cells (or all cells when `moved[c].w != 0`) for cascades in `cascade_mask`.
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
    if (moved.w != 0 || any(before < 0) || any(before >= int3(PROBES))) {
        uint slot = update.wraps[cascade].w;
        storage[update.states_storage][uint3(probe_texel(slot, index), 0u)] = float4(0.0);
    }
}

// Prefix-sum scratch for `schedule_main`:
// `scan_a`: (tier0_c2, tier0_c1, tier0_c0, warming_pairs)
// `scan_b`: (tier1_after_cursor, tier1_before_cursor, active_probes, 0)
groupshared uint4 scan_a[SCHED_THREADS];
groupshared uint4 scan_b[SCHED_THREADS];

// Deterministically selects up to `pair_budget` pairs with zero compaction atomics.
// Tier 0 (state.w == 0) is ordered coarsest cascade first (`c = 2 -> 1 -> 0`);
// Tier 0.5 (0 < state.w < WARM_AGE) finishes initial warming before steady-state updates;
// Tier 1 resumes round-robin from `update.cursor` for settled active probes and periodic rechecks.
[shader("compute")]
[numthreads(SCHED_THREADS, 1, 1)]
void schedule_main(uint3 local: SV_GroupThreadID) {
    ProbeUpdate update = *push.update;
    uint t = local.x;
    uint first = min(t * PAIRS_PER_THREAD, TOTAL_PROBE_PAIRS);
    uint last = min(first + PAIRS_PER_THREAD, TOTAL_PROBE_PAIRS);
    uint cursor = update.cursor % TOTAL_PROBE_PAIRS;
    uint recheck_phase = update.recheck_phase & 7u;
    Texture2D states = textures[update.states_sampled];

    uint t0_lo = 0u;
    uint t0_hi = 0u;
    uint tw_lo = 0u;
    uint tw_hi = 0u;
    uint t1_lo = 0u;
    uint t1_hi = 0u;
    uint cnt_t0_c2 = 0u;
    uint cnt_t0_c1 = 0u;
    uint cnt_t0_c0 = 0u;
    uint cnt_warm = 0u;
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

        bool is_t0 = (s0 == 0.0) || (s1 == 0.0);
        bool needs_warm = !is_t0 && ((s0 > 0.0 && s0 < WARM_AGE) || (s1 > 0.0 && s1 < WARM_AGE));
        // During the cold-start Tier-0 sweep (`bouncing == 0`), hold warming updates until
        // multi-bounce turns on so probes spend their 7 warming passes converging multi-bounce,
        // while still counting `needs_warm` in `unsettled_pairs` so settling never clears early.
        bool is_warm = (update.bouncing != 0u) && needs_warm;
        bool recheck = (g & 7u) == recheck_phase;
        bool p0_t1 = (update.bouncing != 0u) && ((s0 >= WARM_AGE) || (s0 < 0.0 && recheck));
        bool p1_t1 = (update.bouncing != 0u) && ((s1 >= WARM_AGE) || (s1 < 0.0 && recheck));
        bool is_t1 = !is_t0 && !needs_warm && (p0_t1 || p1_t1);

        uint bit = g - first;
        if (is_t0) {
            if (bit < 32u) {
                t0_lo |= (1u << bit);
            } else {
                t0_hi |= (1u << (bit - 32u));
            }
            if (c == 2u) {
                cnt_t0_c2++;
            } else if (c == 1u) {
                cnt_t0_c1++;
            } else {
                cnt_t0_c0++;
            }
        } else if (needs_warm) {
            if (is_warm) {
                if (bit < 32u) {
                    tw_lo |= (1u << bit);
                } else {
                    tw_hi |= (1u << (bit - 32u));
                }
            }
            cnt_warm++;
        } else if (is_t1) {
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

    scan_a[t] = uint4(cnt_t0_c2, cnt_t0_c1, cnt_t0_c0, cnt_warm);
    scan_b[t] = uint4(cnt_t1_after, cnt_t1_before, cnt_active, 0u);
    for (uint apart = 1u; apart < SCHED_THREADS; apart <<= 1u) {
        GroupMemoryBarrierWithGroupSync();
        uint4 prev_a = t >= apart ? scan_a[t - apart] : uint4(0u);
        uint4 prev_b = t >= apart ? scan_b[t - apart] : uint4(0u);
        GroupMemoryBarrierWithGroupSync();
        scan_a[t] += prev_a;
        scan_b[t] += prev_b;
    }
    GroupMemoryBarrierWithGroupSync();

    uint4 tot_a = scan_a[SCHED_THREADS - 1u];
    uint4 tot_b = scan_b[SCHED_THREADS - 1u];
    uint4 excl_a = t > 0u ? scan_a[t - 1u] : uint4(0u);
    uint4 excl_b = t > 0u ? scan_b[t - 1u] : uint4(0u);

    uint base_t0_c2 = 0u;
    uint base_t0_c1 = tot_a.x;
    uint base_t0_c0 = base_t0_c1 + tot_a.y;
    uint base_warm = base_t0_c0 + tot_a.z;
    uint scheduled_warm = (update.bouncing != 0u) ? tot_a.w : 0u;
    uint base_t1_after = base_warm + scheduled_warm;
    uint base_t1_before = base_t1_after + tot_b.x;
    uint total_candidates = base_t1_before + tot_b.y;
    uint selected_pairs = min(total_candidates, update.pair_budget);
    uint entering_pairs = tot_a.x + tot_a.y + tot_a.z;
    uint unsettled_pairs = entering_pairs + tot_a.w;

    uint off_t0_c2 = base_t0_c2 + excl_a.x;
    uint off_t0_c1 = base_t0_c1 + excl_a.y;
    uint off_t0_c0 = base_t0_c0 + excl_a.z;
    uint off_warm = base_warm + excl_a.w;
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
            if (c == 2u) {
                dst = off_t0_c2++;
            } else if (c == 1u) {
                dst = off_t0_c1++;
            } else {
                dst = off_t0_c0++;
            }
        } else if (is_warm) {
            dst = off_warm++;
        } else {
            dst = (g >= cursor) ? off_t1_after++ : off_t1_before++;
        }
        if (dst < update.pair_budget) {
            push.selected[dst] = uint2((c << 16u) | pair_in_c, 0u);
        }
    }

    // Write `control[0]` unconditionally from the return block across all lanes so AMD's driver
    // (25.10.30.02) never drops the pushed pointer behind `if (t == 0)` (exposure.slang). Every
    // thread targeting a lane writes the exact same deterministic value.
    uint lane = t & 3u;
    uint word = select(lane == 0u, selected_pairs,
                select(lane == 1u, unsettled_pairs,
                select(lane == 2u, tot_b.z, entering_pairs)));
    uint old;
    InterlockedExchange(((uint*)push.control)[lane], word, old);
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
groupshared float st_pull_align[RAYS];
groupshared float st_pull_clear[RAYS];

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
    uint packed = push.selected[pair_idx].x;
    uint cascade = packed >> 16u;
    uint pair_in_c = packed & 0xFFFFu;
    uint slot = update.wraps[cascade].w;
    float spacing = max(update.spacings[cascade], 1e-6);
    uint r = local.x;
    float3 rdir = ray_way(update, r);
    uint packed_flags = 0u;

    for (uint half = 0u; half < 2u; half++) {
        uint probe_idx = pair_in_c * 2u + half;
        uint2 probe_xy = probe_texel(slot, probe_idx);
        if (r == 0u) {
            float4 loaded = storage[update.states_storage][uint3(probe_xy, 0u)];
            st_prev = all_finite4(loaded) ? loaded : float4(0.0);
        }
        GroupMemoryBarrierWithGroupSync();

        float3 offset = st_prev.xyz;
        float off_len = length(offset);
        float3 pull_dir = off_len > 0.05 ? (-offset / off_len) : float3(0.0, 1.0, 0.0);

        float reach = push.rays[(pair_idx * 2u + half) * RAYS + r].w;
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
        st_pull_align[r] = dot(rdir, pull_dir);
        st_pull_clear[r] = is_sky ? FARTHEST : (is_front ? reach : 0.0);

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
                if (st_pull_align[o] > st_pull_align[r]) {
                    st_pull_align[r] = st_pull_align[o];
                    st_pull_clear[r] = st_pull_clear[o];
                }
            }
        }
        GroupMemoryBarrierWithGroupSync();

        if (r == 0u) {
            uint backs = st_backs[0];
            float min_front = st_min_front[0];
            float3 min_front_dir = ray_way(update, st_min_front_ray[0]);
            float min_back = st_min_back[0];
            float3 min_back_dir = ray_way(update, st_min_back_ray[0]);
            float farthest_front_dist = st_far_front[0];
            float3 farthest_front_dir = ray_way(update, st_far_front_ray[0]);
            float pull_clearance = st_pull_clear[0];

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
                    if (min_front < 0.15 * spacing) {
                        float push_cells = 0.15 - (min_front / spacing);
                        if (push_cells > 0.05) {
                            float3 cand = offset - min_front_dir * push_cells;
                            float cand_len = length(cand);
                            if (cand_len > MAX_OFFSET) {
                                cand *= MAX_OFFSET / cand_len;
                            }
                            // Ignore sub-fp16 clamping drift when already pinned at `MAX_OFFSET`.
                            if (dot(cand - offset, cand - offset) > 1.0e-6) {
                                new_offset = cand;
                            }
                        }
                    } else if (off_len > 0.05 && min_front > 0.35 * spacing
                               && pull_clearance > (off_len + 0.20) * spacing) {
                        float pull = min(off_len, 0.05);
                        new_offset = offset + pull_dir * pull;
                    }
                }
                bool relocated = any(new_offset != offset);

                // Wide open-air hysteresis (1.8 / 3.0 * spacing) on cascades c < 2 exceeds the
                // 64-ray Fibonacci angular gap so static boundary probes never flap; cascade 2
                // stays active everywhere outside walls.
                if (prev_state <= -1.5) {
                    if (cascade < 2u && !(min_front < 1.8 * spacing)) {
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
                        // When multi-bounce is already live, waking an OFF boundary probe refreshes
                        // its texels (`reset_age`) directly at `WARM_AGE` so rotated-ray grazing
                        // near the open-air threshold never stalls settling.
                        next_state = update.bouncing != 0u ? WARM_AGE : 1.0;
                    }
                } else if (prev_state < 0.0) {
                    if (cascade < 2u && min_front > 3.0 * spacing) {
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
                        next_state = update.bouncing != 0u ? WARM_AGE : 1.0;
                    }
                } else {
                    if (cascade < 2u && min_front > 3.0 * spacing) {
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
                            // Open-air cascade 2 probes (> 3 cells from any geometry) stay active
                            // for sky visibility but mark settled on update 1 so warming budget
                            // goes to near-geometry probes.
                            next_state = (cascade == 2u && min_front > 3.0 * spacing)
                                ? WARM_AGE
                                : 1.0;
                        }
                    } else {
                        // Advance age monotonically so relocation never restarts warming or stalls
                        // settling; when relocated, skip this frame's texel write so `prev_offset`
                        // rays do not overwrite valid texels before next frame traces `new_offset`.
                        active = !relocated;
                        reset_age = false;
                        next_state = min(prev_state + 1.0, float(MAX_AGE));
                    }
                }
            }

            storage[update.states_storage][uint3(probe_xy, 0u)] = float4(new_offset, next_state);
            uint age_u = active ? clamp(uint(next_state + 0.5), 1u, MAX_AGE) : 1u;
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

// Shared tile and preloaded rays for `irradiance_main`.
groupshared float4 irr_rays[RAYS];
groupshared float3 irr_dirs[RAYS];
groupshared float3 irr_nee_dir[NEE_RAYS];
groupshared float3 irr_nee_flux[NEE_RAYS];
groupshared float4 irr_tile[IRRADIANCE_TILE][IRRADIANCE_TILE];

// Integrates geometry-only irradiance (sqrt-encoded RGB) and linear sky visibility (A) for one
// selected probe (`8x8` tile with 1-texel octahedral border), skipping OFF probes.
[shader("compute")]
[numthreads(IRRADIANCE_TILE, IRRADIANCE_TILE, 1)]
void irradiance_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint pair_idx = group.x >> 1u;
    uint half = group.x & 1u;
    if (pair_idx >= push.control[0].x) {
        return;
    }
    uint2 sel = push.selected[pair_idx];
    uint half_flags = (half == 0u) ? (sel.y & 0xFFFFu) : (sel.y >> 16u);
    if ((half_flags & HALF_FLAG_ACTIVE) == 0u) {
        return;
    }
    bool reset_age = (half_flags & HALF_FLAG_RESET_AGE) != 0u;
    uint age = max((half_flags >> HALF_AGE_SHIFT) & HALF_AGE_MASK, 1u);
    uint cascade = sel.x >> 16u;
    uint pair_in_c = sel.x & 0xFFFFu;
    uint probe_idx = pair_in_c * 2u + half;
    ProbeUpdate update = *push.update;
    uint slot = update.wraps[cascade].w;

    uint local_idx = thread.y * IRRADIANCE_TILE + thread.x;
    uint ray_base = (pair_idx * 2u + half) * RAYS;
    irr_rays[local_idx] = push.rays[ray_base + local_idx];
    irr_dirs[local_idx] = ray_way(update, local_idx);
    if (update.emitter_count > 0u && local_idx < NEE_RAYS) {
        uint nee_base = (pair_idx * 2u + half) * NEE_RAYS * 2u + local_idx * 2u;
        irr_nee_dir[local_idx] = push.nee[nee_base].xyz;
        irr_nee_flux[local_idx] = finite(max(push.nee[nee_base + 1u].xyz, 0.0));
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 tile_origin = probe_texel(slot, probe_idx) * IRRADIANCE_TILE;
    bool interior = thread.x >= 1u && thread.x <= IRRADIANCE_SIDE
                 && thread.y >= 1u && thread.y <= IRRADIANCE_SIDE;
    if (interior) {
        float3 dir = texel_way(thread.xy, IRRADIANCE_SIDE);
        float3 geom_sum = float3(0.0);
        float sky_sum = 0.0;
        float w_sum = 0.0;
        for (uint r = 0u; r < RAYS; r++) {
            float4 found = irr_rays[r];
            // Skip opaque backface hits so trapped rays never darken valid probes.
            if (found.w < 0.0) {
                continue;
            }
            float w = max(dot(dir, irr_dirs[r]), 0.0);
            if (found.w >= SKY_MISS_THRESHOLD) {
                sky_sum += w;
            } else {
                geom_sum += finite(max(found.rgb, 0.0)) * w;
            }
            w_sum += w;
        }
        float3 fresh_geom = (w_sum > 1e-5) ? (geom_sum / w_sum) : float3(0.0);
        float fresh_sky = (w_sum > 1e-5) ? (sky_sum / w_sum) : 0.0;
        if (update.emitter_count > 0u) {
            float3 nee_sum = float3(0.0);
            for (uint i = 0u; i < NEE_RAYS; i++) {
                float w = max(dot(dir, irr_nee_dir[i]), 0.0);
                nee_sum += w * irr_nee_flux[i];
            }
            fresh_geom += nee_sum / (PI * float(NEE_RAYS));
        }

        float3 fresh_lin = min(finite(max(fresh_geom, 0.0)), BRIGHTEST);
        float3 fresh_enc = encode_irradiance(fresh_lin);
        float fresh_sky_sat = saturate(fresh_sky);
        float3 kept_lin = fresh_lin;
        float3 kept_enc = fresh_enc;
        float kept_sky = fresh_sky_sat;
        if (!reset_age) {
            float4 prev = storage[update.irradiance_storage][uint3(tile_origin + thread.xy, 0u)];
            if (all_finite4(prev)) {
                kept_enc = max(prev.rgb, 0.0);
                kept_lin = decode_irradiance(kept_enc);
                kept_sky = saturate(prev.a);
            }
        }
        // Warming schedule: `age = 1` (`reset_age`) stores cold-start direct light; `age = 2..=6`
        // uses `0.90` Jacobi multi-bounce sweeps to shed direct-only bias; `age = 7..=WARM_AGE`
        // averages 5 independent 64-ray passes (`1 / (age - 5)`); settled probes drop to `0.025`
        // for temporal stability. Blending runs in linear space before sqrt encoding so Monte Carlo
        // variance suffers zero Jensen energy loss. Sky visibility is single-bounce so it averages
        // smoothly across all passes (`1 / age`).
        float sky_alpha = reset_age ? 1.0 : max(1.0 / float(age), 0.025);
        float base_alpha;
        if (reset_age) {
            base_alpha = 1.0;
        } else if (age <= 6u) {
            base_alpha = 0.90;
        } else if (age <= uint(WARM_AGE)) {
            base_alpha = 1.0 / float(age - 5u);
        } else {
            base_alpha = 0.025;
        }
        // Fast-adapt settled probes only on large darkening (`kept - fresh > 0.35`, as RTXGI's
        // `ProbeBlendingCS` does): a single-frame NEE/WRS outlier spikes upward, never dark. Cap
        // upward steps per update in sqrt-encoded space so one noisy pass cannot inject a bright
        // colored flash that takes ~40 updates at `0.025` to decay.
        float3 darken = kept_enc - fresh_enc;
        float darken_max = max(darken.r, max(darken.g, darken.b));
        float alpha =
            (!reset_age && darken_max > 0.35) ? min(max(base_alpha, 0.15), 1.0) : base_alpha;
        float3 blended_lin = min(finite(max(lerp(kept_lin, fresh_lin, alpha), 0.0)), BRIGHTEST);
        float3 rgb = encode_irradiance(blended_lin);
        if (!reset_age && age > uint(WARM_AGE)) {
            float3 max_enc = kept_enc + max(float3(MAX_BRIGHTEN_STEP), kept_enc * 0.05);
            rgb = min(rgb, max_enc);
        }
        float sky_a = lerp(kept_sky, fresh_sky_sat, sky_alpha);
        irr_tile[thread.y][thread.x] = nearest_half(float4(rgb, sky_a));
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 src = repeated(thread.xy, IRRADIANCE_SIDE);
    storage[update.irradiance_storage][uint3(tile_origin + thread.xy, 0u)] = irr_tile[src.y][src.x];
}

// Shared tile and preloaded ray distances for `distances_main`.
groupshared float3 dist_dirs[RAYS];
groupshared float dist_w0[RAYS];
groupshared float dist_w1[RAYS];
groupshared float4 dist_tile[DISTANCES_TILE][DISTANCES_TILE];

// Integrates cell-normalized radial distance moments (even probe RG, odd probe BA) for one
// selected pair (`16x16` tile with 1-texel octahedral border), avoiding write-write races.
[shader("compute")]
[numthreads(DISTANCES_TILE, DISTANCES_TILE, 1)]
void distances_main(uint3 group: SV_GroupID, uint3 thread: SV_GroupThreadID) {
    uint pair_idx = group.x;
    if (pair_idx >= push.control[0].x) {
        return;
    }
    uint2 sel = push.selected[pair_idx];
    uint flags0 = sel.y & 0xFFFFu;
    uint flags1 = sel.y >> 16u;
    bool active0 = (flags0 & HALF_FLAG_ACTIVE) != 0u;
    bool active1 = (flags1 & HALF_FLAG_ACTIVE) != 0u;
    if (!active0 && !active1) {
        return;
    }

    ProbeUpdate update = *push.update;
    uint cascade = sel.x >> 16u;
    uint pair_in_c = sel.x & 0xFFFFu;
    uint slot = update.wraps[cascade].w;
    float spacing = max(update.spacings[cascade], 1e-6);

    uint local_idx = thread.y * DISTANCES_TILE + thread.x;
    if (local_idx < RAYS) {
        dist_dirs[local_idx] = ray_way(update, local_idx);
        if (active0) {
            dist_w0[local_idx] = push.rays[(pair_idx * 2u) * RAYS + local_idx].w;
        }
        if (active1) {
            dist_w1[local_idx] = push.rays[(pair_idx * 2u + 1u) * RAYS + local_idx].w;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 tile_origin = pair_tile(slot, pair_in_c * 2u) * DISTANCES_TILE;
    bool interior = thread.x >= 1u && thread.x <= DISTANCES_SIDE
                 && thread.y >= 1u && thread.y <= DISTANCES_SIDE;
    if (interior) {
        bool reset0 = (flags0 & HALF_FLAG_RESET_AGE) != 0u;
        bool reset1 = (flags1 & HALF_FLAG_RESET_AGE) != 0u;
        uint age0 = max((flags0 >> HALF_AGE_SHIFT) & HALF_AGE_MASK, 1u);
        uint age1 = max((flags1 >> HALF_AGE_SHIFT) & HALF_AGE_MASK, 1u);

        float4 pair = float4(0.0);
        if (!(active0 && reset0 && active1 && reset1)) {
            pair = storage[update.distances_storage][uint3(tile_origin + thread.xy, 0u)];
        }
        float3 dir = texel_way(thread.xy, DISTANCES_SIDE);
        float inv_spacing = 1.0 / spacing;
        float most_norm2 = MOST_NORM * MOST_NORM;

        if (active0) {
            float sum_r = 0.0;
            float sum_r2 = 0.0;
            float w_sum = 0.0;
            for (uint r = 0u; r < RAYS; r++) {
                float d = max(dot(dir, dist_dirs[r]), 0.0);
                // DISTANCE_POWER = 16.0 via 4 squarings.
                float w = d * d;
                w *= w;
                w *= w;
                w *= w;
                float reach = dist_w0[r];
                float r_norm = reach >= SKY_MISS_THRESHOLD ? MOST_NORM
                    : reach < 0.0 ? min(0.2 * (-reach) * inv_spacing, MOST_NORM)
                    : min(reach * inv_spacing, MOST_NORM);
                sum_r += r_norm * w;
                sum_r2 += (r_norm * r_norm) * w;
                w_sum += w;
            }
            float2 fresh = (w_sum > 1e-6)
                ? float2(clamp(sum_r / w_sum, 0.0, MOST_NORM),
                         clamp(sum_r2 / w_sum, 0.0, most_norm2))
                : float2(MOST_NORM, most_norm2);
            float2 kept = (reset0 || !all_finite2(pair.rg)) ? fresh : max(pair.rg, 0.0);
            float alpha = reset0 ? 1.0 : max(1.0 / float(age0), 0.025);
            pair.rg = lerp(kept, fresh, alpha);
        }

        if (active1) {
            float sum_r = 0.0;
            float sum_r2 = 0.0;
            float w_sum = 0.0;
            for (uint r = 0u; r < RAYS; r++) {
                float d = max(dot(dir, dist_dirs[r]), 0.0);
                float w = d * d;
                w *= w;
                w *= w;
                w *= w;
                float reach = dist_w1[r];
                float r_norm = reach >= SKY_MISS_THRESHOLD ? MOST_NORM
                    : reach < 0.0 ? min(0.2 * (-reach) * inv_spacing, MOST_NORM)
                    : min(reach * inv_spacing, MOST_NORM);
                sum_r += r_norm * w;
                sum_r2 += (r_norm * r_norm) * w;
                w_sum += w;
            }
            float2 fresh = (w_sum > 1e-6)
                ? float2(clamp(sum_r / w_sum, 0.0, MOST_NORM),
                         clamp(sum_r2 / w_sum, 0.0, most_norm2))
                : float2(MOST_NORM, most_norm2);
            float2 kept = (reset1 || !all_finite2(pair.ba)) ? fresh : max(pair.ba, 0.0);
            float alpha = reset1 ? 1.0 : max(1.0 / float(age1), 0.025);
            pair.ba = lerp(kept, fresh, alpha);
        }

        dist_tile[thread.y][thread.x] = nearest_half(pair);
    }
    GroupMemoryBarrierWithGroupSync();

    uint2 src = repeated(thread.xy, DISTANCES_SIDE);
    storage[update.distances_storage][uint3(tile_origin + thread.xy, 0u)] = dist_tile[src.y][src.x];
}
