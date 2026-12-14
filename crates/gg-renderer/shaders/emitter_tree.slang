// A light tree over the path tracer's emitters (Conty Estevez and Kulla, "Importance Sampling of
// Many Lights with Adaptive Tree Splitting", 2018), which trace.slang builds in `emitters_main` and
// walks to pick an emitter.
//
// - A Karras tree ("Maximizing Parallelism in the Construction of BVHs, Octrees, and k-d Trees",
//   2012) over the emitters' centroids, ordered by their Morton codes. Inner node 0 is the root.
//   Inner node `k`'s children are `split` and `split + 1`, each a leaf or an inner node by its flag.
//   The emitter at sorted position `s` is leaf row `count - 1 + s`.
// - Each node bounds its emitters, as pbrt-v4's `LightBounds`: a box, their power, and their
//   normals' cone. A walk weighs each by them, and half its share also by the specular lobe's D
//   toward it.
// - A walk takes a child by its share (`left_share`), so an emitter's chance is the product of the
//   shares on its way. Picking an emitter and finding its chance multiply the same shares in the
//   same order, so they agree to the bit.
// - A key is two words, its index then its Morton code, not one 64-bit integer: a device without
//   ray queries enables no Int64 (gg-gpu), and `walk_main`'s module builds the tree too.

// A node of the tree, a leaf or an inner node.
struct EmitterNode {
    // Its box, holding its emitters of power above 0.
    float3 lo;
    // A leaf's `power_of`; an inner node's, its children's sum.
    float power;
    float3 hi;
    // An inner node's split and which children are leaves; whether any emitter gives off light from
    // both faces.
    uint packed;
    // Its emitters' normals, on the faces rays find: their cone's axis and the cosine of its spread.
    float3 axis;
    float spread;
};

// `EmitterNode::packed`'s parts.
static const uint SPLIT = 0x1FFFFFFFu;
static const uint TWO_SIDED = 1u << 29;
static const uint LEFT_LEAF = 1u << 30;
static const uint RIGHT_LEAF = 1u << 31;

// The deepest a walk goes: the keys' 64 bits each split at most once on a way down.
static const uint MOST_DEPTH = 64;

// Where the tree of `count` emitters keeps its parts in one buffer, each after the one before:
// - its 2 count - 1 nodes;
// - each sorted position's key, the emitter's index and its Morton code (`key_after`), and past
//   `count`, the largest key, to `sorted_rows`;
// - each emitter's sorted position;
// - each inner node's parent and depth, which only the build reads, a refit the depths.
// `TREE_BYTES` in src/trace.rs bounds their size.
struct TreeParts {
    EmitterNode* nodes;
    uint2* keys;
    uint* positions;
    uint* parents;
    uint* depths;
};

// The keys the sort orders: `count` to the next power of two.
uint sorted_rows(uint count) {
    return count <= 1 ? 1 : 1u << (firstbithigh(count - 1) + 1);
}

TreeParts parts_of(EmitterNode* tree, uint count) {
    TreeParts parts;
    parts.nodes = tree;
    parts.keys = (uint2*)(tree + (2 * count - 1));
    parts.positions = (uint*)(parts.keys + sorted_rows(count));
    parts.parents = parts.positions + count;
    parts.depths = parts.parents + count;
    return parts;
}

// Inner node `node`'s children's rows in a tree of `count` emitters.
uint2 children_of(EmitterNode node, uint count) {
    uint split = node.packed & SPLIT;
    uint left = (node.packed & LEFT_LEAF) != 0 ? count - 1 + split : split;
    uint right = (node.packed & RIGHT_LEAF) != 0 ? count + split : split + 1;
    return uint2(left, right);
}

// The specular lobe a walk picks an emitter for: the unit way from the point to its view, and GGX's
// alpha squared there.
struct Lobe {
    float3 view;
    float alpha2;
};

// GGX's D, times π, from `p`, of unit normal `n`, toward the point of `node`'s box nearest `lobe`'s
// mirror way, at the depth of the box's center: a guess at the lobe's most toward the box, the
// peak where that way passes through it. Above 0 everywhere, so no emitter loses every pick by it.
// A bound over the box's bounding sphere would be the peak for a row of emitters seen broadside,
// however far off the lobe.
float lobe_toward(EmitterNode node, float3 p, float3 n, Lobe lobe) {
    float3 mirror = 2.0 * dot(n, lobe.view) * n - lobe.view;
    float3 center = 0.5 * (node.lo + node.hi);
    float along = max(dot(center - p, mirror), 0.0);
    float3 to = clamp(p + along * mirror, node.lo, node.hi) - p;
    float cos_h = 1.0;
    if (dot(to, to) > 0.0) {
        float3 halfway = lobe.view + normalize(to);
        float across2 = dot(halfway, halfway);
        cos_h = across2 > 0.0 ? max(dot(halfway, n), 0.0) * rsqrt(across2) : 1.0;
    }
    float spread = cos_h * cos_h * (lobe.alpha2 - 1.0) + 1.0;
    return lobe.alpha2 / (spread * spread);
}

// `node`'s power toward `p`, on a surface of unit normal `n`, by its bounds, as pbrt-v4's
// `LightBounds::Importance` but for distance: times the most of its normals' cosine toward `p` and
// of `n`'s cosine toward its box. 0 where none of its light can reach `p` from above `n`'s horizon,
// as next-event estimation takes only the reflection.
float lighting(EmitterNode node, float3 p, float3 n) {
    if (!(node.power > 0.0)) {
        return 0.0;
    }
    float3 center = 0.5 * (node.lo + node.hi);
    float3 half_size = 0.5 * (node.hi - node.lo);
    float3 out = p - center;
    // Exact for the box, where the cones below are for its bounding sphere: none of it above `n`'s
    // horizon, or for normals of no spread, `p` behind each face. A parent's box holds its
    // children's, so where these cut both children they cut it too, and no walk stops there.
    if (dot(half_size, abs(n)) <= dot(out, n)) {
        return 0.0;
    }
    bool two_sided = (node.packed & TWO_SIDED) != 0;
    float behind = dot(out, node.axis) + dot(half_size, abs(node.axis));
    if (node.spread >= 1.0 && !two_sided && behind <= 0.0) {
        return 0.0;
    }
    float radius2 = dot(half_size, half_size);
    float distance2 = dot(out, out);
    // Inside its bounding sphere, light can come from any way.
    if (distance2 <= radius2) {
        return node.power;
    }
    float3 away = out * rsqrt(distance2);
    // The cone of ways from `p` to the sphere: θ_b.
    float cos_b = sqrt(1.0 - radius2 / distance2);
    float sin_b = sqrt(radius2 / distance2);
    // The least angle between a normal and the way to `p`: θ_w less the cone's spread θ_o, less
    // θ_b; each cosine and sine of a clamped difference.
    float cos_w = dot(node.axis, away);
    if (two_sided) {
        cos_w = abs(cos_w);
    }
    float sin_w = sqrt(max(1.0 - cos_w * cos_w, 0.0));
    float cos_o = node.spread;
    float sin_o = sqrt(max(1.0 - cos_o * cos_o, 0.0));
    float cos_x = cos_w > cos_o ? 1.0 : cos_w * cos_o + sin_w * sin_o;
    float sin_x = cos_w > cos_o ? 0.0 : sin_w * cos_o - cos_w * sin_o;
    float facing = cos_x > cos_b ? 1.0 : cos_x * cos_b + sin_x * sin_b;
    // Emitters give off light only in front of them: θ_e = π/2.
    if (facing <= 0.0) {
        return 0.0;
    }
    // The least angle between `n` and a way to the box: θ_i less θ_b.
    float cos_i = -dot(n, away);
    float sin_i = sqrt(max(1.0 - cos_i * cos_i, 0.0));
    float lit = cos_i > cos_b ? 1.0 : cos_i * cos_b + sin_i * sin_b;
    if (lit <= 0.0) {
        return 0.0;
    }
    return node.power * facing * lit;
}

// The share of a walk at `p`, on a surface of unit normal `n`, that takes `left` over `right`; -1
// where neither can light `p`. Each child's importance is its `lighting` over a distance squared,
// and the share the mean of two: by distances to each box's nearest point, floored at 1 cm, and to
// its farthest corner. Cycles takes that mean for its emitters. One distance does worse on
// Bistro's emitters: to the center, clamped as pbrt-v4 or Cycles clamps it, a tenth of points draw
// picks bringing 12 to 15 times their light's share, against 6.7; to the nearest point alone, a
// box holding `p` takes nearly every pick, however dim.
//
// Half the share weighs each child by `lobe`'s D toward it too (`lobe_toward`), and keeps it above
// 0 where the lobe's guess is far off. In three views of Bistro, against no lobe, the lobe alone
// left 1% fewer to 8% more isolated specks, and half of it 3 to 10% fewer.
float left_share(EmitterNode left, EmitterNode right, float3 p, float3 n, Lobe lobe) {
    float lit_left = lighting(left, p, n);
    float lit_right = lighting(right, p, n);
    if (lit_left == 0.0 && lit_right == 0.0) {
        return -1.0;
    }
    if (lit_right == 0.0) {
        return 1.0;
    }
    if (lit_left == 0.0) {
        return 0.0;
    }
    float ratio = lit_right / lit_left;
    float3 near_left = p - clamp(p, left.lo, left.hi);
    float3 near_right = p - clamp(p, right.lo, right.hi);
    float3 far_left = max(abs(p - left.lo), abs(p - left.hi));
    float3 far_right = max(abs(p - right.lo), abs(p - right.hi));
    float near = max(dot(near_left, near_left), 1e-4) / max(dot(near_right, near_right), 1e-4);
    float far = max(dot(far_left, far_left), 1e-4) / max(dot(far_right, far_right), 1e-4);
    float lobe_ratio = ratio * lobe_toward(right, p, n, lobe) / lobe_toward(left, p, n, lobe);
    float share = 0.5 / (1.0 + ratio * near) + 0.5 / (1.0 + ratio * far);
    float lobe_share = 0.5 / (1.0 + lobe_ratio * near) + 0.5 / (1.0 + lobe_ratio * far);
    return 0.5 * (share + lobe_share);
}

// The narrowest cone holding cones `a` and `b`, each an axis and the cosine of its spread, as
// pbrt-v4's `Union` of `DirectionCone`s.
float4 cone_holding(float4 a, float4 b) {
    float spread_a = acos(clamp(a.w, -1.0, 1.0));
    float spread_b = acos(clamp(b.w, -1.0, 1.0));
    // The angle between their axes, accurate near 0 and π.
    float between = dot(a.xyz, b.xyz) < 0.0
        ? PI - 2.0 * asin(min(0.5 * length(a.xyz + b.xyz), 1.0))
        : 2.0 * asin(min(0.5 * length(b.xyz - a.xyz), 1.0));
    if (min(between + spread_b, PI) <= spread_a) {
        return a;
    }
    if (min(between + spread_a, PI) <= spread_b) {
        return b;
    }
    float spread = 0.5 * (spread_a + between + spread_b);
    float3 across = cross(a.xyz, b.xyz);
    if (spread >= PI || dot(across, across) == 0.0) {
        return float4(a.xyz, -1.0);
    }
    // `a`'s axis turned toward `b`'s, about their cross product.
    float turned = spread - spread_a;
    float3 toward = cross(normalize(across), a.xyz);
    return float4(a.xyz * cos(turned) + toward * sin(turned), cos(spread));
}

// The node bounding `a`'s and `b`'s emitters, its `packed` holding `TWO_SIDED` alone. A node of power
// 0 adds nothing, as pbrt-v4's `Union` of `LightBounds`.
EmitterNode joined(EmitterNode a, EmitterNode b) {
    if (!(a.power > 0.0)) {
        b.packed &= TWO_SIDED;
        return b;
    }
    if (!(b.power > 0.0)) {
        a.packed &= TWO_SIDED;
        return a;
    }
    EmitterNode out;
    out.lo = min(a.lo, b.lo);
    out.hi = max(a.hi, b.hi);
    out.power = a.power + b.power;
    out.packed = (a.packed | b.packed) & TWO_SIDED;
    float4 cone = cone_holding(float4(a.axis, a.spread), float4(b.axis, b.spread));
    out.axis = cone.xyz;
    out.spread = cone.w;
    return out;
}

// `v`'s low 10 bits, each followed by two 0 bits.
uint spread_bits(uint v) {
    v = (v | (v << 16)) & 0x030000FFu;
    v = (v | (v << 8)) & 0x0300F00Fu;
    v = (v | (v << 4)) & 0x030C30C3u;
    v = (v | (v << 2)) & 0x09249249u;
    return v;
}

// The 30-bit Morton code of `p` in the box from `lo` to `hi`.
uint morton(float3 p, float3 lo, float3 hi) {
    float3 unit = select(hi > lo, (p - lo) / (hi - lo), 0.0);
    uint3 q = uint3(clamp(unit * 1024.0, 0.0, 1023.0));
    return (spread_bits(q.x) << 2) | (spread_bits(q.y) << 1) | spread_bits(q.z);
}

// Whether key `a` sorts after key `b`: by their codes, then their indices.
bool key_after(uint2 a, uint2 b) {
    return a.y != b.y ? a.y > b.y : a.x > b.x;
}

// The bits keys `i` and `j` share before they differ, code first, or -1 where `j` is past the
// `count` sorted.
int common_bits(uint2* keys, uint count, int i, int j) {
    if (j < 0 || j >= int(count)) {
        return -1;
    }
    uint2 differ = keys[i] ^ keys[j];
    uint high = differ.y;
    uint low = differ.x;
    if (high != 0) {
        return 31 - int(firstbithigh(high));
    }
    return low != 0 ? 63 - int(firstbithigh(low)) : 64;
}

// Inner node `i`'s split, and the other end of the sorted positions it holds (Karras, 2012, figure
// 4). Keys are unique, their index breaking ties, so neighbors never share every bit.
uint2 split_of(uint2* keys, uint count, int i) {
    int d = common_bits(keys, count, i, i + 1) > common_bits(keys, count, i, i - 1) ? 1 : -1;
    int least = common_bits(keys, count, i, i - d);
    int most = 2;
    while (common_bits(keys, count, i, i + most * d) > least) {
        most *= 2;
    }
    int length = 0;
    for (int step = most / 2; step >= 1; step /= 2) {
        if (common_bits(keys, count, i, i + (length + step) * d) > least) {
            length += step;
        }
    }
    int end = i + length * d;
    int shared = common_bits(keys, count, i, end);
    int split = 0;
    int step = length;
    do {
        step = (step + 1) >> 1;
        if (common_bits(keys, count, i, i + (split + step) * d) > shared) {
            split += step;
        }
    } while (step > 1);
    return uint2(i + split * d + min(d, 0), end);
}
