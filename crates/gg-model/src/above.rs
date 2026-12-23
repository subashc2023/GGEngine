//! Ground seen from straight above, a pixel at a time.
//!
//! A mesh holds color at its corners, so its detail ends some pixels wide. Here a line falls from each
//! pixel to the shape, which says its height, slope, color and roughness there. So detail ends at the
//! pixel, and a floor takes a few seconds where its mesh took minutes.
//!
//! Pixels go in blocks. Each block asks only what of the shape is near it, on every core. Leaves and
//! blades are triangles still, drawn over the shape's heights at 16 places a pixel.

use gg_core::math::{Vec2, Vec3};

use crate::field::{Band, Points, Spare, TAPS};
use crate::finish::{Finish, Spot, Surface};
use crate::growth::{Blades, Leaves, MOST};
use crate::lot::{Dice, PAST};
use crate::mesh::Mesh;
use crate::shape::{Shape, long};
use crate::{Part, spread};

/// What a pixel of ground shows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seen {
    /// Its share that's ground, 0 to 1. The rest is of that share.
    pub cover: f32,
    /// Metres over z = 0.
    pub height: f32,
    /// Linear RGB.
    pub color: Vec3,
    /// The mean way out, shorter than 1 where the pixel's surface faces many ways.
    pub normal: Vec3,
    pub roughness: f32,
    pub metallic: f32,
    pub glow: Vec3,
    /// Its share that a game colors.
    pub tint: f32,
}

/// A piece of a set as its metre shows it from above.
#[derive(Clone, Debug)]
pub struct Above {
    /// Pixels a side.
    pub side: usize,
    /// Rows from the top, which is the back.
    pub pixels: Vec<Seen>,
}

/// Pixels along a block's side.
const BLOCK: usize = 20;

/// Places along a pixel's side that leaves and blades are drawn at.
const FINE: usize = 4;

/// Marks a place that nothing is at.
const NOTHING: u32 = u32::MAX;

/// Where a line down met a shape.
struct Met {
    at: Vec3,
    out: Vec3,
    finish: Finish,
}

/// Room kept from block to block.
#[derive(Default)]
struct Room {
    points: Points,
    distances: Vec<f32>,
    spare: Spare,
}

/// A line down that hasn't met anything yet: which it is, how far down it is, and how far from the
/// surface it was a step above.
struct Falling {
    line: usize,
    z: f32,
    before: Option<(f32, f32)>,
    steps: u32,
}

/// Where lines down through `places`, each within `half` metres of `middle` both ways, first meet
/// `shape` over z = 0. `fine` is a pixel's size.
fn fall(
    shape: &Shape,
    places: &[Vec2],
    middle: Vec2,
    half: f32,
    fine: f32,
    room: &mut Room,
) -> Vec<Option<Met>> {
    let mut met: Vec<Option<Met>> = (0..places.len()).map(|_| None).collect();
    let (_, high) = shape.bounds();
    let tall = half.max(0.004) * 2.0;
    let mut top = high.z + fine;
    let mut falling: Vec<Falling> = (0..places.len())
        .map(|line| Falling {
            line,
            z: top,
            before: None,
            steps: 0,
        })
        .collect();
    let asks = shape.asks() + fine;
    // Farther off, a step may pass a bump that isn't there yet, and then comes back.
    room.spare.band = Band::round(fine * 4.0);
    while top > 0.0 && !falling.is_empty() {
        let low = (top - tall).max(-fine);
        let center = middle.extend((top + low) / 2.0);
        let reach = long(Vec3::new(half, half, (top - low) / 2.0)) + fine;
        if shape.near(center, reach).1 > 0.0 {
            top = low;
            for one in &mut falling {
                one.z = one.z.min(top);
            }
            continue;
        }
        let (near, ..) = shape.near_by(center, reach + asks, true);
        let mut found: Vec<(usize, f32)> = Vec::new();
        let mut below = Vec::new();
        while !falling.is_empty() {
            room.points.clear();
            for one in &falling {
                room.points.push(places[one.line].extend(one.z));
            }
            room.distances.resize(falling.len(), 0.0);
            near.fill(&room.points, &mut room.distances, &mut room.spare);
            let mut kept = Vec::with_capacity(falling.len());
            for (mut one, &d) in falling.into_iter().zip(&room.distances) {
                one.steps += 1;
                if d < 0.0 {
                    // Past it: back to where a straight line between has none.
                    match one.before {
                        Some((z, before)) if one.z < z - fine * 0.02 && one.steps < 80 => {
                            let t = (before / (before - d)).clamp(0.05, 0.95);
                            one.z = z + (one.z - z) * t;
                        }
                        _ => {
                            found.push((one.line, one.z));
                            continue;
                        }
                    }
                } else if d < fine * 0.01 || one.steps >= 80 && d < fine * 0.5 {
                    found.push((one.line, one.z));
                    continue;
                } else {
                    // As steep as it has shown itself, which lands near the surface in a few steps, and
                    // no farther than twice what it says.
                    let step = match one.before {
                        Some((z, before)) if before > d && z > one.z => {
                            (d * (z - one.z) / (before - d)).clamp(d * 0.7, d * 1.6)
                        }
                        _ => d * 0.8,
                    };
                    one.before = Some((one.z, d));
                    one.z -= step.max(fine * 0.05);
                }
                if one.z < low {
                    below.push(one);
                } else {
                    kept.push(one);
                }
            }
            falling = kept;
        }
        if !found.is_empty() {
            finish(&near, places, &found, fine, room, &mut met);
        }
        // They go on from the top of the next, where the last step's slope may be another shape's.
        for one in &mut below {
            one.z = one.z.max(low - tall * 0.5);
            one.steps = 0;
        }
        falling = below;
        top = low;
    }
    met
}

/// What `near` shows where lines met it.
fn finish(
    near: &Shape,
    places: &[Vec2],
    found: &[(usize, f32)],
    fine: f32,
    room: &mut Room,
    met: &mut [Option<Met>],
) {
    let away = fine * 0.5;
    let mut slopes = vec![Vec3::ZERO; found.len()];
    room.distances.resize(found.len(), 0.0);
    for tap in TAPS {
        room.points.clear();
        for &(line, z) in found {
            room.points.push(places[line].extend(z) + tap * away);
        }
        near.fill(&room.points, &mut room.distances, &mut room.spare);
        for (slope, d) in slopes.iter_mut().zip(&room.distances) {
            *slope += tap * *d;
        }
    }
    for (&(line, z), slope) in found.iter().zip(slopes) {
        if z < 0.0 {
            continue;
        }
        let at = places[line].extend(z);
        let out = slope.normalize_or(Vec3::Z);
        met[line] = Some(Met {
            at,
            out,
            finish: near.shown(at, &Spot::on(at, out)),
        });
    }
}

/// A leaf or a blade: its triangles in its mesh, and what its surface takes light as.
struct Thing {
    mesh: usize,
    /// Its first index, and the one past its last.
    indices: [usize; 2],
    surface: Surface,
    low: Vec2,
    high: Vec2,
}

/// What grows of `part`, as a mesh and its things, drawn for pixels `fine` metres across.
fn grown(part: &Part, fine: f32, index: usize) -> Result<Option<(Mesh, Vec<Thing>)>, String> {
    enum Kind<'a> {
        Leaf(&'a Leaves),
        Blade(&'a Blades),
    }
    let (kind, shape, count, seed, far) = match part {
        Part::Solid { .. } => return Ok(None),
        Part::Leaves(of) => (Kind::Leaf(of), &of.over, of.count, of.seed, of.size * 1.3),
        Part::Blades(of) => {
            let far = of.height * of.lean.abs() + of.width;
            (Kind::Blade(of), &of.over, of.count, of.seed, far)
        }
    };
    if count > MOST {
        return Err(format!(
            "a part grows at most {MOST} leaves or blades, not {count}"
        ));
    }
    if shape.is_nothing() {
        return Ok(None);
    }
    // Each in every metre it reaches the piece from, by cells of a grid.
    let edge = 0.5 + far.min(PAST);
    let cells = ((edge * 2.0 / (fine * BLOCK as f32)) as usize).clamp(4, 64);
    let size = edge * 2.0 / cells as f32;
    let mut feet: Vec<Vec<(u32, Vec2)>> = vec![Vec::new(); cells * cells];
    for thing in 0..count {
        let mut dice = Dice::of(seed, thing);
        let place = Vec2::new(dice.roll(-0.5, 0.5), dice.roll(-0.5, 0.5));
        for way in 0..9 {
            let at = place + Vec2::new((way % 3) as f32 - 1.0, (way / 3) as f32 - 1.0);
            if at.abs().max_element() < edge {
                let cell = ((at + edge) / size)
                    .as_uvec2()
                    .min(gg_core::math::UVec2::splat(cells as u32 - 1));
                feet[cell.y as usize * cells + cell.x as usize].push((thing, at));
            }
        }
    }
    let made = spread(feet.len(), usize::MAX, |cell| {
        let mut room = Room::default();
        let mut mesh = Mesh::default();
        let mut things = Vec::new();
        let feet = &feet[cell];
        if feet.is_empty() {
            return (mesh, things);
        }
        let places: Vec<Vec2> = feet.iter().map(|(_, at)| *at).collect();
        let middle =
            Vec2::new((cell % cells) as f32 + 0.5, (cell / cells) as f32 + 0.5) * size - edge;
        let met = fall(shape, &places, middle, size / 2.0, fine, &mut room);
        for (&(thing, _), met) in feet.iter().zip(met) {
            let Some(met) = met else {
                continue;
            };
            let mut dice = Dice::of(seed, thing);
            // Its place.
            dice.roll(0.0, 1.0);
            dice.roll(0.0, 1.0);
            let (first, from) = (mesh.indices.len(), mesh.positions.len());
            let foot = (met.at, met.out);
            match kind {
                Kind::Leaf(of) => of.grow(&mut mesh, foot, met.finish, &mut dice, false),
                Kind::Blade(of) if met.out.z >= 0.55 => {
                    of.grow(&mut mesh, foot, &met.finish, &mut dice, false);
                }
                Kind::Blade(_) => continue,
            }
            let corners = mesh.positions[from..].iter().map(|at| at.truncate());
            let (low, high) = corners
                .fold((Vec2::INFINITY, Vec2::NEG_INFINITY), |(low, high), at| {
                    (low.min(at), high.max(at))
                });
            things.push(Thing {
                mesh: index,
                indices: [first, mesh.indices.len()],
                surface: Surface {
                    roughness: met.finish.roughness(),
                    ..met.finish.surface
                },
                low,
                high,
            });
        }
        (mesh, things)
    });
    let (mut whole, mut things) = (Mesh::default(), Vec::new());
    for (mesh, own) in made {
        let (vertices, first) = (whole.positions.len() as u32, whole.indices.len());
        whole.positions.extend(mesh.positions);
        whole.normals.extend(mesh.normals);
        whole.colors.extend(mesh.colors);
        whole
            .indices
            .extend(mesh.indices.into_iter().map(|at| at + vertices));
        things.extend(own.into_iter().map(|thing| Thing {
            indices: thing.indices.map(|at| at + first),
            ..thing
        }));
    }
    Ok(Some((whole, things)))
}

/// A growth's triangle over a place in a pixel, and where in it that is.
#[derive(Clone, Copy)]
struct Over {
    thing: u32,
    triangle: u32,
    share: [f32; 2],
}

/// A block as it's drawn, `FINE` places along each pixel.
struct Fine {
    /// Which of the block's `Met`s each place shows, or [`NOTHING`].
    which: Vec<u32>,
    /// How high it is there.
    z: Vec<f32>,
    over: Vec<Option<Over>>,
}

/// The parts of a piece as its metre shows them, `side` pixels across.
pub(crate) fn seen(parts: &[Part], side: usize) -> Result<Above, String> {
    let fine = 1.0 / side as f32;
    let solids = parts.iter().filter_map(|part| match part {
        Part::Solid { shape, .. } => Some(shape.clone()),
        Part::Leaves(_) | Part::Blades(_) => None,
    });
    let solid = Shape::any(solids.collect());
    let (mut meshes, mut things) = (Vec::new(), Vec::new());
    for part in parts {
        if let Some((mesh, own)) = grown(part, fine, meshes.len())? {
            meshes.push(mesh);
            things.extend(own);
        }
    }
    let blocks = side.div_ceil(BLOCK);
    // The things over each block.
    let mut over: Vec<Vec<u32>> = vec![Vec::new(); blocks * blocks];
    let block_of = |at: f32| {
        (at * side as f32 / BLOCK as f32)
            .floor()
            .clamp(-1.0, blocks as f32)
    };
    for (index, thing) in things.iter().enumerate() {
        let (left, right) = (block_of(thing.low.x + 0.5), block_of(thing.high.x + 0.5));
        let (up, down) = (block_of(0.5 - thing.high.y), block_of(0.5 - thing.low.y));
        for row in (up.max(0.0) as usize)
            ..=(down.min(blocks as f32 - 1.0).max(-1.0) as isize).max(0) as usize
        {
            for column in
                (left.max(0.0) as usize)..=(right.min(blocks as f32 - 1.0).max(0.0)) as usize
            {
                if down >= 0.0 && right >= 0.0 && up < blocks as f32 && left < blocks as f32 {
                    over[row * blocks + column].push(index as u32);
                }
            }
        }
    }
    let drawn = spread(blocks * blocks, usize::MAX, |block| {
        let first = [block % blocks * BLOCK, block / blocks * BLOCK];
        let drawing = Drawing {
            side,
            first,
            size: first.map(|from| BLOCK.min(side - from)),
            meshes: &meshes,
            things: &things,
        };
        drawing.block(&solid, &over[block])
    });
    let mut pixels = vec![Seen::default(); side * side];
    for (block, drawn) in drawn.into_iter().enumerate() {
        let [left, top] = [block % blocks * BLOCK, block / blocks * BLOCK];
        let wide = BLOCK.min(side - left);
        for (row, line) in drawn.chunks_exact(wide).enumerate() {
            let at = (top + row) * side + left;
            pixels[at..at + wide].copy_from_slice(line);
        }
    }
    Ok(Above { side, pixels })
}

/// What a block is drawn from: its first pixel and its size, across then down.
struct Drawing<'a> {
    side: usize,
    first: [usize; 2],
    size: [usize; 2],
    meshes: &'a [Mesh],
    things: &'a [Thing],
}

impl Drawing<'_> {
    /// Where in the metre the place `across` and `down` in pixels from the block's first is.
    fn place(&self, across: f32, down: f32) -> Vec2 {
        let side = self.side as f32;
        Vec2::new(
            (self.first[0] as f32 + across) / side - 0.5,
            0.5 - (self.first[1] as f32 + down) / side,
        )
    }

    fn block(&self, solid: &Shape, over: &[u32]) -> Vec<Seen> {
        let [wide, tall] = self.size;
        let fine = 1.0 / self.side as f32;
        let mut room = Room::default();
        // A pixel past each side, to tell where the ground jumps.
        let past = wide + 2;
        let middles = (0..past * (tall + 2))
            .map(|at| self.place((at % past) as f32 - 0.5, (at / past) as f32 - 0.5));
        let places: Vec<Vec2> = middles.collect();
        let middle = self.place(wide as f32 / 2.0, tall as f32 / 2.0);
        let half = (wide.max(tall) as f32 / 2.0 + 1.0) * fine;
        let mut met = fall(solid, &places, middle, half, fine, &mut room);
        let mut drawn = Fine {
            which: vec![NOTHING; wide * tall * FINE * FINE],
            z: vec![f32::NEG_INFINITY; wide * tall * FINE * FINE],
            over: if over.is_empty() {
                Vec::new()
            } else {
                vec![None; wide * tall * FINE * FINE]
            },
        };
        // The pixels that are a mix, each asked at more places.
        let (mut rough, mut more) = (Vec::new(), Vec::new());
        for y in 0..tall {
            for x in 0..wide {
                let at = (y + 1) * past + x + 1;
                let around = [at - 1, at + 1, at - past, at + past];
                let own = met[at].as_ref();
                let clear = own.is_none() || around.iter().any(|&near| met[near].is_none());
                if clear && around.iter().all(|&near| met[near].is_none()) && own.is_none() {
                    continue;
                }
                let jumps = |near: &usize| match (own, &met[*near]) {
                    (Some(a), Some(b)) => {
                        let way = b.at - a.at;
                        let slope = |of: &Met| -of.out.dot(way.with_z(0.0)) / of.out.z.max(0.2);
                        let off = (way.z - slope(a)).abs().min((way.z - slope(b)).abs());
                        off > fine * 1.2
                    }
                    _ => true,
                };
                if around.iter().any(jumps) {
                    let grid = if clear { FINE } else { FINE / 2 };
                    rough.push((x, y, grid));
                    more.extend((0..grid * grid).map(|of| {
                        let within = |of: usize| (of as f32 + 0.5) / grid as f32;
                        self.place(x as f32 + within(of % grid), y as f32 + within(of / grid))
                    }));
                } else {
                    self.fill(
                        &mut drawn,
                        [x, y],
                        at as u32,
                        own.expect("it's over ground"),
                    );
                }
            }
        }
        if !more.is_empty() {
            let mut next = met.len();
            met.extend(fall(solid, &more, middle, half, fine, &mut room));
            for (x, y, grid) in rough {
                for of in 0..grid * grid {
                    if let Some(own) = &met[next] {
                        let wide = FINE / grid;
                        for place in 0..wide * wide {
                            let across = of % grid * wide + place % wide;
                            let down = of / grid * wide + place / wide;
                            self.set(
                                &mut drawn,
                                [x * FINE + across, y * FINE + down],
                                next as u32,
                                own,
                            );
                        }
                    }
                    next += 1;
                }
            }
        }
        for &thing in over {
            self.lay(&mut drawn, thing);
        }
        (0..wide * tall)
            .map(|at| self.pixel(&drawn, &met, [at % wide, at / wide]))
            .collect()
    }

    /// Has every place of a pixel show `own`.
    fn fill(&self, drawn: &mut Fine, [x, y]: [usize; 2], index: u32, own: &Met) {
        for place in 0..FINE * FINE {
            self.set(
                drawn,
                [x * FINE + place % FINE, y * FINE + place / FINE],
                index,
                own,
            );
        }
    }

    fn set(&self, drawn: &mut Fine, [across, down]: [usize; 2], index: u32, own: &Met) {
        let at = down * self.size[0] * FINE + across;
        drawn.which[at] = index;
        // On the plane it's part of.
        let place = self.place(
            (across as f32 + 0.5) / FINE as f32,
            (down as f32 + 0.5) / FINE as f32,
        );
        let way = place - own.at.truncate();
        drawn.z[at] = own.at.z - own.out.truncate().dot(way) / own.out.z.max(0.2);
    }

    /// Draws a leaf or a blade over what's there.
    fn lay(&self, drawn: &mut Fine, index: u32) {
        let thing = &self.things[index as usize];
        let mesh = &self.meshes[thing.mesh];
        let [wide, tall] = self.size.map(|size| size * FINE);
        let scale = (self.side * FINE) as f32;
        let origin = self.place(0.0, 0.0);
        for triangle in (thing.indices[0]..thing.indices[1]).step_by(3) {
            let corners = [0, 1, 2].map(|i| mesh.positions[mesh.indices[triangle + i] as usize]);
            // Its corners in places from the block's first, across then down.
            let flat = corners.map(|at| {
                let from = (at.truncate() - origin) * scale;
                Vec2::new(from.x, -from.y)
            });
            let (u, v) = (flat[1] - flat[0], flat[2] - flat[0]);
            let whole = u.x * v.y - u.y * v.x;
            // Its back, or its edge.
            if whole > -1e-6 {
                continue;
            }
            let low = flat[0].min(flat[1]).min(flat[2]);
            let high = flat[0].max(flat[1]).max(flat[2]);
            let ends = |low: f32, high: f32, most: usize| {
                let first = (low - 0.5).ceil().max(0.0) as usize;
                let last = (high - 0.5).floor().min(most as f32 - 1.0);
                first..(last + 1.0).max(first as f32) as usize
            };
            for y in ends(low.y, high.y, tall) {
                for x in ends(low.x, high.x, wide) {
                    let p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5) - flat[0];
                    let b = (p.x * v.y - p.y * v.x) / whole;
                    let c = (u.x * p.y - u.y * p.x) / whole;
                    if b < 0.0 || c < 0.0 || b + c > 1.0 {
                        continue;
                    }
                    let z = corners[0].z
                        + (corners[1].z - corners[0].z) * b
                        + (corners[2].z - corners[0].z) * c;
                    let at = y * wide + x;
                    if z > drawn.z[at] && z > 0.0 {
                        drawn.z[at] = z;
                        drawn.over[at] = Some(Over {
                            thing: index,
                            triangle: triangle as u32,
                            share: [b, c],
                        });
                    }
                }
            }
        }
    }

    /// The mean of a pixel's places.
    fn pixel(&self, drawn: &Fine, met: &[Option<Met>], [x, y]: [usize; 2]) -> Seen {
        let mut seen = Seen::default();
        let mut add = |z: f32, color: Vec3, normal: Vec3, rough: f32, surface: &Surface| {
            seen.cover += 1.0;
            seen.height += z;
            seen.color += color.clamp(Vec3::ZERO, Vec3::ONE);
            seen.normal += normal;
            seen.roughness += rough;
            seen.metallic += surface.metallic;
            seen.glow += surface.glow;
            seen.tint += f32::from(u8::from(surface.tint));
        };
        for place in 0..FINE * FINE {
            let at = (y * FINE + place / FINE) * self.size[0] * FINE + x * FINE + place % FINE;
            if let Some(Some(over)) = drawn.over.get(at) {
                let thing = &self.things[over.thing as usize];
                let mesh = &self.meshes[thing.mesh];
                let [b, c] = over.share;
                let mix = |of: &[Vec3]| {
                    let [i, j, k] =
                        [0, 1, 2].map(|i| of[mesh.indices[over.triangle as usize + i] as usize]);
                    i * (1.0 - b - c) + j * b + k * c
                };
                let normal = mix(&mesh.normals).normalize_or(Vec3::Z);
                add(
                    drawn.z[at],
                    mix(&mesh.colors),
                    normal,
                    thing.surface.roughness,
                    &thing.surface,
                );
            } else if let Some(own) = met.get(drawn.which[at] as usize).and_then(Option::as_ref) {
                add(
                    drawn.z[at],
                    own.finish.color,
                    own.out,
                    own.finish.roughness(),
                    &own.finish.surface,
                );
            }
        }
        if seen.cover == 0.0 {
            return seen;
        }
        let share = 1.0 / seen.cover;
        Seen {
            cover: seen.cover / (FINE * FINE) as f32,
            height: seen.height * share,
            color: seen.color * share,
            normal: seen.normal * share,
            roughness: seen.roughness * share,
            metallic: seen.metallic * share,
            glow: seen.glow * share,
            tint: seen.tint * share,
        }
    }
}
